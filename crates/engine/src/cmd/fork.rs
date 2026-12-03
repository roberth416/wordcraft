//! Private build: the engine commands the fork adds, and the hook other crates add theirs through.
//!
//! Every command here is built from the existing commands' own `run` functions (`select.range`,
//! `text.insert`, `review.newComment`, `review.accept`…), called inside one outer command, so
//! `Session::run` gives the whole thing one undo step and rolls all of it back on an error. No
//! upstream function is reached past its public command, which keeps this file the only engine
//! code to carry when the fork takes upstream changes.
//!
//! - `review.replaceRange`: replace a range inside one paragraph as a tracked change, under a given
//!   author ("Claude", "Grok"), with tracking forced on for that edit only. The session's own user
//!   name is never changed.
//! - `review.commentRange`: a comment on an explicit range, under a given author.
//! - `review.acceptByAuthor` / `review.rejectByAuthor`: resolve every change one author made.
//!
//! Other crates (the AI crate, later brand kits and templates) add commands with [`register`]
//! before the first session is made; [`registry`](super::registry) includes them.

use std::sync::Mutex;

use serde_json::{Value, json};
use wordcraft_doc::Pos;

use super::{parse_pos, pos_json};
use crate::{CmdError, CmdResult, CommandSpec, Selection, Session, p};

/// The longest author name accepted (Word's own limit is 255 characters).
const MAX_AUTHOR: usize = 255;

/// At most this many changes are resolved by one accept-or-reject-by-author run.
const MAX_RESOLVE: usize = 100_000;

static EXTENSIONS: Mutex<Vec<CommandSpec>> = Mutex::new(Vec::new());

/// Adds commands from another crate to every registry made after this call. A command whose id is
/// already registered (by the engine or an earlier call) is skipped, so the engine's own commands
/// can't be replaced and registering twice is harmless.
pub fn register(specs: Vec<CommandSpec>) {
    if let Ok(mut list) = EXTENSIONS.lock() {
        for spec in specs {
            if !list.iter().any(|s| s.id == spec.id) {
                list.push(spec);
            }
        }
    }
}

/// What an observer does once the command it saw has run: given the session and the result.
pub type After = Box<dyn FnOnce(&mut Session, &Result<Value, CmdError>)>;

/// An observer of top-level commands (`Session::run`, not commands called inside another): sees
/// the session and the command before it runs and may return what to do after it (to compare
/// the two states). It must return `None` fast for commands it doesn't watch.
pub type Observer = fn(&mut Session, &str, &Value) -> Option<After>;

static OBSERVERS: Mutex<Vec<Observer>> = Mutex::new(Vec::new());

/// Adds an observer of every session's top-level commands (voice profiles learn this way).
/// The same function twice is kept once.
pub fn observe(f: Observer) {
    if let Ok(mut list) = OBSERVERS.lock()
        && !list.iter().any(|g| std::ptr::fn_addr_eq(*g, f))
    {
        list.push(f);
    }
}

/// Called by `Session::run` before a command: the observers' after-steps.
pub(crate) fn before(s: &mut Session, id: &str, params: &Value) -> Vec<After> {
    let list: Vec<Observer> = match OBSERVERS.lock() {
        Ok(list) if !list.is_empty() => list.clone(),
        _ => return Vec::new(),
    };
    list.into_iter().filter_map(|f| f(s, id, params)).collect()
}

/// Called by `Session::run` after a command with what [`before`] returned.
pub(crate) fn after(steps: Vec<After>, s: &mut Session, result: &Result<Value, CmdError>) {
    for step in steps {
        step(s, result);
    }
}

/// The fork's engine commands, then every registered extension that doesn't reuse an id in `taken`.
pub(super) fn specs(taken: &[CommandSpec]) -> Vec<CommandSpec> {
    let mut v = vec![
        CommandSpec::new("review.replaceRange", "Replace Range as Tracked Change", "Review › Tracking", replace_range)
            .params(r#"{"anchor": pos, "focus": pos (same paragraph), "text": string (no line breaks; "" deletes), "author"?: string (default: the session's user name)}"#),
        CommandSpec::new("review.commentRange", "New Comment on Range", "Review › Comments", comment_range)
            .params(r#"{"anchor": pos, "focus": pos, "text": string, "author"?: string (default: the session's user name)}"#),
        CommandSpec::new("review.acceptByAuthor", "Accept Changes by Author", "Review › Changes", |s, v| by_author(s, v, true))
            .params(r#"{"author": string}"#),
        CommandSpec::new("review.rejectByAuthor", "Reject Changes by Author", "Review › Changes", |s, v| by_author(s, v, false))
            .params(r#"{"author": string}"#),
        CommandSpec::new("proof.engines", "Proofing Engines", "Review › Proofing", proof_engines)
            .pure()
            .params(r#"{"builtin"?: bool, "harper"?: bool, "save"?: bool (default true)} (no params: which engines are on)"#),
    ];
    if let Ok(list) = EXTENSIONS.lock() {
        for spec in list.iter() {
            if !taken.iter().chain(v.iter()).any(|t| t.id == spec.id) {
                v.push(spec.clone());
            }
        }
    }
    v
}

/// Runs another registered command's `run` inside the command running now (no undo step and no
/// rollback of its own: the outer command has both), refusing it when it is disabled. For
/// extension commands built from existing ones, as the commands in this file are.
pub fn call(s: &mut Session, id: &str, params: &Value) -> CmdResult {
    let spec = s.registry.get(id).cloned().ok_or_else(|| CmdError::Failed(format!("the `{id}` command is missing")))?;
    if let Some(why) = (spec.enabled)(s) {
        return Err(CmdError::Disabled(why.to_string()));
    }
    (spec.run)(s, params)
}

/// The `author` parameter, checked: present and plain, or absent (the session's user name).
fn author_param(v: &Value) -> Result<Option<String>, CmdError> {
    let Some(raw) = v.get("author") else { return Ok(None) };
    let Some(author) = raw.as_str() else { return Err(CmdError::Params("`author` must be a string".into())) };
    let author = author.trim();
    if author.is_empty() || author.chars().count() > MAX_AUTHOR || author.chars().any(char::is_control) {
        return Err(CmdError::Params(format!("`author` must be 1–{MAX_AUTHOR} plain characters")));
    }
    Ok(Some(author.to_string()))
}

/// Runs `f` as `author` (when given) and, with `track`, with Track Changes on; puts both back
/// afterwards whatever `f` returned.
pub fn as_author<T>(
    s: &mut Session,
    author: Option<String>,
    track: bool,
    f: impl FnOnce(&mut Session) -> Result<T, CmdError>,
) -> Result<T, CmdError> {
    let previous_author = author.map(|a| std::mem::replace(&mut s.author, a));
    let previous_track = s.doc.settings.track_changes;
    if track {
        s.doc.settings.track_changes = true;
    }
    let out = f(s);
    if track {
        s.doc.settings.track_changes = previous_track;
    }
    if let Some(a) = previous_author {
        s.author = a;
    }
    out
}

/// Marks the selection (what a command just inserted, such as a chart) as a tracked insertion
/// by the session's author. For insertions whose own command doesn't record one: upstream's
/// `insert.chart` adds its chart untracked even with Track Changes on.
pub fn mark_inserted(s: &mut Session) -> Result<(), CmdError> {
    let (a, b) = s.sel.ordered();
    if a == b {
        return Ok(());
    }
    let rid = super::new_revision(s, wordcraft_doc::RevisionKind::Insert);
    s.doc.format_range(&a, &b, &|p| {
        p.ins = Some(rid);
        p.del = None;
    })?;
    Ok(())
}

/// A position parameter that names a real place: an existing paragraph and a character boundary.
fn pos_param(s: &Session, v: &Value, key: &str) -> Result<Pos, CmdError> {
    let pos = v.get(key).and_then(parse_pos).ok_or_else(|| CmdError::Params(format!("`{key}` must be a position")))?;
    let para = s.doc.para_at(&pos).ok_or_else(|| CmdError::Params(format!("`{key}` is not in a paragraph")))?;
    if pos.off > para.text.len() || !para.text.is_char_boundary(pos.off) {
        return Err(CmdError::Params(format!("`{key}` is not a character boundary in its paragraph")));
    }
    Ok(pos)
}

fn replace_range(s: &mut Session, v: &Value) -> CmdResult {
    let a = pos_param(s, v, "anchor")?;
    let b = pos_param(s, v, "focus")?;
    if a.story != b.story || a.path != b.path {
        return Err(CmdError::Params("`anchor` and `focus` must be in the same paragraph".into()));
    }
    let text = p::str(v, "text").ok_or_else(|| CmdError::Params("`text` must be a string".into()))?.to_string();
    if text.contains(['\n', '\r']) {
        return Err(CmdError::Params("`text` must stay within one paragraph (no line breaks)".into()));
    }
    let author = author_param(v)?;
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    if start == end && text.is_empty() {
        return Ok(json!({"start": pos_json(&start), "end": pos_json(&end), "changed": false}));
    }
    let used = author.clone().unwrap_or_else(|| s.author.clone());
    as_author(s, author, true, |s| {
        s.sel = Selection { anchor: start.clone(), focus: end.clone() };
        if text.is_empty() {
            call(s, "text.delete", &json!({}))?;
        } else {
            // `raw`: exactly this text, no AutoCorrect or AutoFormat.
            call(s, "text.insert", &json!({"text": text, "raw": true}))?;
        }
        Ok(())
    })?;
    let after = s.sel.focus.clone();
    Ok(json!({"start": pos_json(&start), "end": pos_json(&after), "author": used, "changed": true}))
}

fn comment_range(s: &mut Session, v: &Value) -> CmdResult {
    let a = pos_param(s, v, "anchor")?;
    let b = pos_param(s, v, "focus")?;
    if a.story != b.story {
        return Err(CmdError::Params("`anchor` and `focus` must be in the same story".into()));
    }
    let text = p::str(v, "text").ok_or_else(|| CmdError::Params("`text` must be a string".into()))?.to_string();
    if text.trim().is_empty() {
        return Err(CmdError::Params("`text` must not be empty".into()));
    }
    let author = author_param(v)?;
    as_author(s, author, false, |s| {
        s.sel = Selection { anchor: a, focus: b };
        call(s, "review.newComment", &json!({"text": text}))
    })
}

/// The first change by `author` in `review.changes`' list, as (start, end), and how many it lists.
fn first_by(s: &mut Session, author: &str) -> Result<(Option<(Value, Value)>, usize), CmdError> {
    let list = call(s, "review.changes", &json!({}))?;
    let items = list.as_array().cloned().unwrap_or_default();
    let found = items
        .iter()
        .find(|c| c.get("author").and_then(Value::as_str) == Some(author))
        .and_then(|c| Some((c.get("start")?.clone(), c.get("end")?.clone())));
    Ok((found, items.len()))
}

fn by_author(s: &mut Session, v: &Value, accept: bool) -> CmdResult {
    let author = author_param(v)?.ok_or_else(|| CmdError::Params("`author` is required".into()))?;
    let command = if accept { "review.accept" } else { "review.reject" };
    let mut resolved = 0usize;
    let mut before = usize::MAX;
    while resolved < MAX_RESOLVE {
        let (found, count) = first_by(s, &author)?;
        let Some((start, end)) = found else { break };
        // A change that resolving left in place would loop forever: stop instead.
        if count >= before {
            return Err(CmdError::Failed(format!("a change by {author} could not be resolved")));
        }
        before = count;
        let (Some(a), Some(b)) = (parse_pos(&start), parse_pos(&end)) else { break };
        s.sel = Selection { anchor: a, focus: b };
        call(s, command, &json!({}))?;
        resolved += 1;
    }
    Ok(json!({"author": author, "resolved": resolved, "accepted": accept}))
}

/// `proof.engines`: switch the built-in checker and Harper on or off (saved to
/// `proofing.json` unless `save` is false), then re-proof. No params: which are on.
fn proof_engines(s: &mut Session, v: &Value) -> CmdResult {
    let flag = |key: &str| match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(CmdError::Params(format!("`{key}`: true or false"))),
    };
    let (builtin, harper) = (flag("builtin")?, flag("harper")?);
    let save = flag("save")?.unwrap_or(true);
    let mut e = wordcraft_proofing::engines();
    if builtin.is_some() || harper.is_some() {
        e.builtin = builtin.unwrap_or(e.builtin);
        e.harper = harper.unwrap_or(e.harper);
        wordcraft_proofing::install(e);
        if save {
            e.save().map_err(|err| CmdError::Failed(format!("couldn't save the proofing engines: {err}")))?;
        }
        s.relayout();
    }
    Ok(json!({"builtin": e.builtin, "harper": e.harper}))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;

    fn session(text: &str) -> Session {
        let mut s = Session::new(wordcraft_doc::Document::from_text(text));
        s.author = "Robert".into();
        s
    }

    fn pos(off: usize) -> serde_json::Value {
        json!({"block": 0, "off": off})
    }

    #[test]
    fn proof_engines_reports_and_checks_its_params() {
        // Only reads the switches: flipping them here would race other tests' proofing.
        let mut s = session("Text.");
        let on = s.run("proof.engines", &json!({})).unwrap();
        assert_eq!(on["builtin"], json!(wordcraft_proofing::engines().builtin));
        assert!(s.run("proof.engines", &json!({"harper": "yes"})).is_err());
    }

    fn changes(s: &mut Session) -> Vec<serde_json::Value> {
        s.run("review.changes", &json!({})).unwrap().as_array().cloned().unwrap()
    }

    /// The replacement is tracked under the given author even with tracking off, the user name is
    /// left alone, tracking goes back off, and Undo takes the whole replacement back.
    #[test]
    fn replace_range_is_tracked_as_its_author_and_undoes_in_one_step() {
        let mut s = session("The quick brown fox.");
        assert!(!s.doc.settings.track_changes);
        let r = s.run("review.replaceRange", &json!({"anchor": pos(4), "focus": pos(9), "text": "slow", "author": "Claude"})).unwrap();
        assert_eq!(r["author"], "Claude");
        assert_eq!(s.author, "Robert", "the user name is unchanged");
        assert!(!s.doc.settings.track_changes, "tracking is back off");
        let list = changes(&mut s);
        assert!(list.iter().any(|c| c["kind"] == "insert" && c["author"] == "Claude" && c["text"] == "slow"), "{list:?}");
        assert!(list.iter().any(|c| c["kind"] == "delete" && c["author"] == "Claude" && c["text"] == "quick"), "{list:?}");
        assert_eq!(s.doc.final_text(wordcraft_doc::StoryRef::Body).trim_end(), "The slow brown fox.");
        s.run("edit.undo", &json!({})).unwrap();
        assert!(changes(&mut s).is_empty(), "one undo step");
        assert_eq!(s.doc.final_text(wordcraft_doc::StoryRef::Body).trim_end(), "The quick brown fox.");
    }

    /// Rejecting by author takes back only that author's changes; accepting keeps them.
    #[test]
    fn reject_and_accept_by_author_touch_only_that_author() {
        let mut s = session("One two three four.");
        // The later range first: a tracked replacement keeps the deleted text and adds the new,
        // so offsets after it move (callers apply edits from the end backwards for this reason).
        s.run("review.replaceRange", &json!({"anchor": pos(14), "focus": pos(18), "text": "4", "author": "Grok"})).unwrap();
        s.run("review.replaceRange", &json!({"anchor": pos(4), "focus": pos(7), "text": "2", "author": "Claude"})).unwrap();
        let r = s.run("review.rejectByAuthor", &json!({"author": "Claude"})).unwrap();
        assert!(r["resolved"].as_u64().unwrap() >= 1);
        let text = s.doc.final_text(wordcraft_doc::StoryRef::Body);
        assert!(text.contains("One two three"), "Claude's change is gone: {text}");
        assert!(changes(&mut s).iter().all(|c| c["author"] == "Grok"), "Grok's change is still pending");
        s.run("review.acceptByAuthor", &json!({"author": "Grok"})).unwrap();
        assert!(changes(&mut s).is_empty());
        assert!(s.doc.final_text(wordcraft_doc::StoryRef::Body).contains("three 4."));
    }

    /// A comment on an explicit range carries the given author, not the user's name.
    #[test]
    fn comment_range_uses_the_given_author_and_range() {
        let mut s = session("Revenue grew 10% while costs fell.");
        s.run("review.commentRange", &json!({"anchor": pos(13), "focus": pos(16), "text": "Table 2 says 12%.", "author": "Claude"})).unwrap();
        let list = s.run("review.comments", &json!({})).unwrap();
        let c = &list.as_array().unwrap()[0];
        assert_eq!(c["author"], "Claude");
        assert_eq!(c["text"], "Table 2 says 12%.");
        assert_eq!(s.author, "Robert");
    }

    /// Bad parameters are refused before anything changes.
    #[test]
    fn bad_parameters_are_refused() {
        let mut s = session("Short.");
        for bad in [
            json!({"anchor": pos(0), "focus": pos(3), "text": "a\nb"}),
            json!({"anchor": pos(0), "focus": pos(99), "text": "x"}),
            json!({"anchor": pos(0), "focus": pos(3), "text": "x", "author": ""}),
            json!({"anchor": pos(0), "focus": pos(3)}),
        ] {
            assert!(s.run("review.replaceRange", &bad).is_err(), "{bad}");
        }
        assert!(s.run("review.acceptByAuthor", &json!({})).is_err());
        assert_eq!(s.doc.final_text(wordcraft_doc::StoryRef::Body).trim_end(), "Short.");
    }
}
