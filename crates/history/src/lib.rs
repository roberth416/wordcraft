//! Version history for the private build.
//!
//! Every save keeps a snapshot of the document (a `.docx`, as saved), and you can take one by hand
//! with a label ("Sent to editor"). The Writer pane's History part shows them as a timeline,
//! compares any snapshot with the document now (or two snapshots) side by side, paragraph by
//! paragraph, and restores one, as one undo step, after keeping the current version as a
//! snapshot too, so restoring never loses anything.
//!
//! Snapshots live in `history/` in the settings folder, a folder per document (named by a hash
//! of its path), and take at most [`CAP_BYTES`] (1 GB) in all: past that, the oldest automatic
//! snapshots go first, then the oldest labelled ones; a document's newest snapshot always stays.
//! A save that changed nothing since the last snapshot adds none.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordcraft_doc::{Document, StoryRef};
use wordcraft_engine::cmd::fork::{self, After};
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Session};

/// The most snapshots may take, in bytes, across every document.
pub const CAP_BYTES: u64 = 1 << 30;
/// The most paragraphs a comparison looks at.
const MAX_COMPARE: usize = 5000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    /// Unix seconds.
    pub time: i64,
    #[serde(default)]
    pub label: String,
    pub words: usize,
    pub bytes: u64,
    /// Taken by a save (not by hand).
    pub auto: bool,
    /// FNV-1a of the bytes, to skip a save that changed nothing.
    pub hash: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Index {
    pub name: String,
    pub path: String,
    pub snapshots: Vec<Snapshot>,
}

struct State {
    root: PathBuf,
    cap: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn root() -> Option<(PathBuf, u64)> {
    STATE.lock().ok()?.as_ref().map(|s| (s.root.clone(), s.cap))
}

/// `history/` in the settings folder.
pub fn default_root() -> Option<PathBuf> {
    wordcraft_control_key::settings_dir().map(|d| d.join("history"))
}

/// Starts version history in `root` (capped at `cap` bytes): registers the `history.*` commands
/// and takes a snapshot after every successful save.
pub fn install(root: PathBuf, cap: u64) {
    *STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(State { root, cap });
    fork::register(specs());
    fork::observe(observer);
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// The folder name for a document: its path's hash, or none for a document never saved.
pub fn key(s: &Session) -> Option<String> {
    s.path.as_ref().map(|p| format!("{:016x}", fnv(p.to_string_lossy().as_bytes())))
}

/// Words in the body.
pub fn words(doc: &Document) -> usize {
    doc.final_text(StoryRef::Body).split_whitespace().count()
}

fn read_index(dir: &Path) -> Index {
    std::fs::read_to_string(dir.join("index.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_index(dir: &Path, index: &Index) -> std::io::Result<()> {
    let tmp = dir.join("index.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(index).map_err(std::io::Error::other)?)?;
    std::fs::rename(tmp, dir.join("index.json"))
}

/// Keeps a snapshot of `s`'s document. `None` when it matches the newest one already kept, or the
/// document has never been saved.
pub fn snapshot(s: &Session, label: &str, auto: bool) -> Result<Option<Snapshot>, String> {
    let (root, cap) = root().ok_or("version history isn't set up in this program")?;
    let Some(key) = key(s) else { return Ok(None) };
    let bytes = wordcraft_docx::write(&s.doc).map_err(|e| format!("couldn't make the snapshot: {e}"))?;
    // Saving stamps the modified time and revision: leave those out when telling whether
    // anything changed.
    let hash = {
        let mut same = s.doc.clone();
        same.core.modified.clear();
        same.core.revision = 0;
        same.core.last_modified_by.clear();
        format!("{:016x}", fnv(&wordcraft_docx::write(&same).unwrap_or_default()))
    };
    let dir = root.join(&key);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut index = read_index(&dir);
    if label.is_empty() && index.snapshots.last().is_some_and(|l| l.hash == hash) {
        return Ok(None);
    }
    let time = wordcraft_engine::cmd::now_unix();
    let mut id = format!("{time}");
    let mut n = 1;
    while index.snapshots.iter().any(|x| x.id == id) {
        n += 1;
        id = format!("{time}-{n}");
    }
    std::fs::write(dir.join(format!("{id}.docx")), &bytes).map_err(|e| e.to_string())?;
    let snap = Snapshot {
        id,
        time: time as i64,
        label: label.trim().chars().take(120).collect(),
        words: words(&s.doc),
        bytes: bytes.len() as u64,
        auto,
        hash,
    };
    index.snapshots.push(snap.clone());
    if let Some(p) = &s.path {
        index.path = p.to_string_lossy().into_owned();
        index.name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    write_index(&dir, &index).map_err(|e| e.to_string())?;
    enforce_cap(&root, cap);
    Ok(Some(snap))
}

/// Total bytes of every snapshot.
pub fn usage(root: &Path) -> u64 {
    folders(root).iter().map(|(_, i)| i.snapshots.iter().map(|s| s.bytes).sum::<u64>()).sum()
}

fn folders(root: &Path) -> Vec<(PathBuf, Index)> {
    std::fs::read_dir(root).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).map(|e| (e.path(), read_index(&e.path()))).collect()
}

/// Deletes the oldest snapshots until all of them fit in `cap`: automatic ones first, then
/// labelled ones, never a document's newest.
pub fn enforce_cap(root: &Path, cap: u64) {
    let mut all = folders(root);
    let mut total: u64 = all.iter().map(|(_, i)| i.snapshots.iter().map(|s| s.bytes).sum::<u64>()).sum();
    for pass_auto in [true, false] {
        while total > cap {
            // The oldest removable snapshot in any folder.
            let pick = all
                .iter()
                .enumerate()
                .flat_map(|(f, (_, idx))| {
                    let newest = idx.snapshots.len().saturating_sub(1);
                    idx.snapshots.iter().enumerate().filter(move |(i, s)| *i != newest && s.auto == pass_auto).map(move |(i, s)| (s.time, f, i))
                })
                .min();
            let Some((_, f, i)) = pick else { break };
            let (dir, idx) = &mut all[f];
            let gone = idx.snapshots.remove(i);
            let _ = std::fs::remove_file(dir.join(format!("{}.docx", gone.id)));
            let _ = write_index(dir, idx);
            total = total.saturating_sub(gone.bytes);
        }
    }
}

fn dir_of(s: &Session) -> Result<PathBuf, CmdError> {
    let (root, _) = root().ok_or_else(|| CmdError::Failed("version history isn't set up in this program".into()))?;
    let key = key(s).ok_or_else(|| CmdError::Disabled("save the document first: its history starts with its first save".into()))?;
    Ok(root.join(key))
}

fn load(s: &Session, id: &str) -> Result<Document, CmdError> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return Err(CmdError::Params("`id`: a snapshot id from history.list".into()));
    }
    let bytes = std::fs::read(dir_of(s)?.join(format!("{id}.docx"))).map_err(|_| CmdError::Params(format!("there's no snapshot {id}")))?;
    wordcraft_docx::read(&bytes).map_err(|e| CmdError::Failed(format!("the snapshot couldn't be read: {e}")))
}

// ---------------------------------------------------------------- comparing

/// One row of a side-by-side comparison.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    /// same, changed, removed (only on the left), added (only on the right).
    pub kind: &'static str,
    pub left: String,
    pub right: String,
}

fn paragraphs(doc: &Document) -> Vec<String> {
    doc.para_paths(StoryRef::Body)
        .iter()
        .filter_map(|p| doc.para(StoryRef::Body, p))
        .map(|p| p.plain_text().replace('\u{FFFC}', "").trim_end().to_string())
        .take(MAX_COMPARE)
        .collect()
}

/// `a` against `b`, paragraph by paragraph: a longest-common-subsequence match, a removed
/// paragraph right before an added one shown as one changed row.
pub fn compare(a: &[String], b: &[String]) -> Vec<Row> {
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut rows: Vec<Row> = Vec::new();
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            rows.push(Row { kind: "same", left: a[i].clone(), right: b[j].clone() });
            i += 1;
            j += 1;
        } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            rows.push(Row { kind: "removed", left: a[i].clone(), right: String::new() });
            i += 1;
        } else {
            // An added paragraph right after a removed one is a change to it.
            match rows.last_mut() {
                Some(last) if last.kind == "removed" => {
                    last.kind = "changed";
                    last.right = b[j].clone();
                }
                _ => rows.push(Row { kind: "added", left: String::new(), right: b[j].clone() }),
            }
            j += 1;
        }
    }
    rows
}

// ---------------------------------------------------------------- commands

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("history.list", "Version History", "File › Info", list_cmd).pure(),
        CommandSpec::new("history.snapshot", "Keep This Version", "File › Info", |s, v| {
            let label = v.get("label").and_then(Value::as_str).unwrap_or("Kept by hand");
            match snapshot(s, label, false).map_err(CmdError::Failed)? {
                Some(snap) => Ok(json!({"snapshot": snap})),
                None => Err(CmdError::Disabled("save the document first: its history starts with its first save".into())),
            }
        })
        .pure()
        .params(r#"{"label"?: string}"#),
        CommandSpec::new("history.compare", "Compare Versions", "File › Info", compare_cmd)
            .pure()
            .params(r#"{"id": snapshot id, "with"?: snapshot id (default: the document now)} → {"rows": [{"kind": "same|changed|removed|added", "left", "right"}], "changed": n}"#),
        CommandSpec::new("history.restore", "Restore Version", "File › Info", restore_cmd).params(r#"{"id": snapshot id} (keeps the current version first; one undo step)"#),
        CommandSpec::new("history.delete", "Delete Version", "File › Info", delete_cmd).pure().params(r#"{"id": snapshot id}"#),
        CommandSpec::new("history.usage", "Version History Space", "File › Info", |_, _| {
            let (root, cap) = root().ok_or_else(|| CmdError::Failed("version history isn't set up in this program".into()))?;
            Ok(json!({"bytes": usage(&root), "cap": cap}))
        })
        .pure(),
    ]
}

fn list_cmd(s: &mut Session, _: &Value) -> CmdResult {
    let Ok(dir) = dir_of(s) else { return Ok(json!({"snapshots": [], "saved": false})) };
    let mut snaps = read_index(&dir).snapshots;
    snaps.reverse();
    Ok(json!({"snapshots": snaps, "saved": true, "words": words(&s.doc)}))
}

fn compare_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let id = v.get("id").and_then(Value::as_str).unwrap_or("");
    let left = paragraphs(&load(s, id)?);
    let right = match v.get("with").and_then(Value::as_str) {
        Some(other) => paragraphs(&load(s, other)?),
        None => paragraphs(&s.doc),
    };
    let rows = compare(&left, &right);
    let changed = rows.iter().filter(|r| r.kind != "same").count();
    Ok(json!({"rows": rows, "changed": changed}))
}

fn restore_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let doc = load(s, &id)?;
    let kept = snapshot(s, "Before restoring", false).map_err(CmdError::Failed)?;
    s.doc = doc;
    let start = wordcraft_doc::Pos { story: StoryRef::Body, path: wordcraft_doc::Path(vec![0]), off: 0 };
    s.sel = wordcraft_engine::Selection { anchor: start.clone(), focus: start };
    s.relayout();
    Ok(json!({"restored": id, "kept": kept.map(|k| k.id)}))
}

fn delete_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let id = v.get("id").and_then(Value::as_str).unwrap_or("");
    let dir = dir_of(s)?;
    let mut index = read_index(&dir);
    let before = index.snapshots.len();
    index.snapshots.retain(|x| x.id != id);
    if index.snapshots.len() == before {
        return Err(CmdError::Params(format!("there's no snapshot {id}")));
    }
    let _ = std::fs::remove_file(dir.join(format!("{id}.docx")));
    write_index(&dir, &index).map_err(|e| CmdError::Failed(e.to_string()))?;
    Ok(json!({"deleted": id}))
}

/// After a successful save, keep a snapshot.
fn observer(_: &mut Session, id: &str, _: &Value) -> Option<After> {
    if !matches!(id, "file.save" | "file.saveAs") {
        return None;
    }
    Some(Box::new(|s: &mut Session, result: &Result<Value, CmdError>| {
        if result.is_ok() {
            // A failed snapshot never fails the save.
            let _ = snapshot(s, "", true);
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    static TURN: Mutex<()> = Mutex::new(());

    fn setup(name: &str) -> (std::sync::MutexGuard<'static, ()>, PathBuf) {
        let guard = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("wc-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        install(dir.join("history"), CAP_BYTES);
        (guard, dir)
    }

    fn save(s: &mut Session, path: &Path) {
        s.run("file.saveAs", &json!({"path": path.to_string_lossy()})).unwrap();
    }

    #[test]
    fn saves_keep_snapshots_compare_side_by_side_and_restore_in_one_undo() {
        let (_turn, dir) = setup("main");
        let mut s = Session::new(Document::from_text("Chapter one.\nIt was dark.\nThe end."));
        assert!(s.run("history.snapshot", &json!({})).is_err(), "no history before the first save");
        let path = dir.join("novel.docx");
        save(&mut s, &path);
        save(&mut s, &path);
        assert_eq!(s.run("history.list", &json!({})).unwrap()["snapshots"].as_array().unwrap().len(), 1, "an unchanged save adds none");
        s.run("text.insert", &json!({"text": "Then "})).unwrap();
        save(&mut s, &path);
        let list = s.run("history.list", &json!({})).unwrap();
        let snaps = list["snapshots"].as_array().unwrap();
        assert_eq!(snaps.len(), 2);
        let first = snaps[1]["id"].as_str().unwrap().to_string();
        let cmp = s.run("history.compare", &json!({"id": first})).unwrap();
        let rows = cmp["rows"].as_array().unwrap();
        assert_eq!(cmp["changed"], 1, "{rows:?}");
        assert!(rows.iter().any(|r| r["kind"] == "changed" && r["left"] == "Chapter one." && r["right"] == "Then Chapter one."), "{rows:?}");
        s.run("history.restore", &json!({"id": first})).unwrap();
        assert!(s.doc.final_text(StoryRef::Body).starts_with("Chapter one."));
        let after = s.run("history.list", &json!({})).unwrap();
        assert_eq!(after["snapshots"][0]["label"], "Before restoring", "the current version was kept first");
        s.run("edit.undo", &json!({})).unwrap();
        assert!(s.doc.final_text(StoryRef::Body).starts_with("Then Chapter one."), "one undo takes the restore back");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_cap_drops_oldest_automatic_snapshots_first_and_keeps_each_newest() {
        let (_turn, dir) = setup("cap");
        let mut s = Session::new(Document::from_text("Draft."));
        let path = dir.join("a.docx");
        save(&mut s, &path);
        s.run("history.snapshot", &json!({"label": "Sent"})).unwrap();
        for i in 0..3 {
            s.run("text.insert", &json!({"text": format!("more {i} ")})).unwrap();
            save(&mut s, &path);
        }
        let root = dir.join("history");
        let all = read_index(&root.join(key(&s).unwrap())).snapshots;
        assert_eq!(all.len(), 5);
        let one = all[0].bytes;
        enforce_cap(&root, one * 2 + one / 2);
        let left = read_index(&root.join(key(&s).unwrap())).snapshots;
        assert!(left.iter().any(|x| x.label == "Sent"), "labelled snapshots go after automatic ones");
        assert_eq!(left.last().map(|x| &x.id), all.last().map(|x| &x.id), "the newest stays");
        assert_eq!(left.len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn compare_pairs_changes_and_keeps_order() {
        let a: Vec<String> = ["A", "B", "C", "D"].map(String::from).to_vec();
        let b: Vec<String> = ["A", "B2", "C", "E", "D"].map(String::from).to_vec();
        let kinds: Vec<&str> = compare(&a, &b).iter().map(|r| r.kind).collect();
        assert_eq!(kinds, ["same", "changed", "same", "added", "same"]);
    }
}
