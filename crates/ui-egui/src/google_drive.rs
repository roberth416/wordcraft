//! Google Drive in File › Open, File › Save As and the title bar, through the folder that Google
//! Drive for desktop keeps in sync.
//!
//! WordCraft never talks to Google. It reads and writes ordinary files in that folder, exactly as
//! it does anywhere else on disk, and Google Drive for desktop uploads them. So there is no
//! sign-in here, no token, no network code and nothing to leak: the account is the one the person
//! already signed in to Drive for desktop with, and every save keeps WordCraft's own AutoSave,
//! recovery copies and recent list.
//!
//! Where the folder is:
//! - macOS: `~/Library/CloudStorage/GoogleDrive-<account>/My Drive`.
//! - Windows: `<letter>:\My Drive`, the drive letter Drive for desktop mounts.
//! - Anywhere: `WORDCRAFT_GOOGLE_DRIVE_DIR` names the folder outright (any other synced folder
//!   works the same way).

use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Names the Drive folder outright, ahead of looking for Drive for desktop.
pub const OVERRIDE_VAR: &str = "WORDCRAFT_GOOGLE_DRIVE_DIR";

/// What a command says when there is no Drive folder on this computer. Not a failure: there is
/// nothing to fail.
pub const UNAVAILABLE: &str = "Google Drive isn't set up on this computer: install Google Drive for desktop and sign in, then your Drive shows up in File › Open and File › Save As";

/// How long a found (or missing) folder is trusted before looking again, so the title bar can ask
/// every frame and still notice Drive for desktop being installed or signed out.
const RECHECK: Duration = Duration::from_secs(10);

/// How long the recent-documents list is kept before the Open page reads the folder again.
#[cfg(not(target_arch = "wasm32"))]
const RESCAN: Duration = Duration::from_secs(30);

/// How deep the recent-documents scan walks below My Drive, and how many entries it reads at
/// most, so a Drive with a million files still answers in a moment.
const SCAN_DEPTH: usize = 4;
const SCAN_BUDGET: usize = 5000;

/// How many documents the Open page lists.
pub const LISTED: usize = 10;

/// The Drive folder on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveFolder {
    /// My Drive: the folder whose files Drive for desktop syncs.
    pub root: PathBuf,
    /// The account Drive for desktop is signed in with, where the folder's name says it.
    pub account: Option<String>,
}

/// A document in the Drive folder, as the Open page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveDocument {
    pub path: PathBuf,
    pub name: String,
    /// The folder it is in, below My Drive ("" for My Drive itself).
    pub folder: String,
    /// Last changed, in seconds since the Unix epoch.
    pub modified: i64,
}

// ---------------------------------------------------------------- finding the folder

/// The Drive folder, looked for again at most every few seconds.
pub fn folder() -> Option<DriveFolder> {
    static CACHE: Mutex<Option<(Instant, Option<DriveFolder>)>> = Mutex::new(None);
    let Ok(mut cache) = CACHE.lock() else { return detect() };
    if let Some((at, found)) = cache.as_ref()
        && at.elapsed() < RECHECK
    {
        return found.clone();
    }
    let found = detect();
    *cache = Some((Instant::now(), found.clone()));
    found
}

/// Looks for the Drive folder now: the override first, then Drive for desktop's own place.
pub fn detect() -> Option<DriveFolder> {
    if let Some(dir) = std::env::var_os(OVERRIDE_VAR).filter(|d| !d.is_empty()) {
        let root = PathBuf::from(dir);
        return root.is_dir().then_some(DriveFolder { root, account: None });
    }
    // Tests never look at the real Drive of whoever runs them: only a folder they name.
    if cfg!(test) {
        return None;
    }
    platform_candidates().into_iter().next()
}

#[cfg(target_os = "macos")]
fn platform_candidates() -> Vec<DriveFolder> {
    let Some(home) = std::env::var_os("HOME") else { return Vec::new() };
    in_cloud_storage(&Path::new(&home).join("Library").join("CloudStorage"))
}

#[cfg(windows)]
fn platform_candidates() -> Vec<DriveFolder> {
    // Drive for desktop mounts as a drive letter, G: unless that one was taken. Only a letter
    // with a `My Drive` folder counts.
    ('D'..='Z')
        .map(|letter| PathBuf::from(format!("{letter}:\\My Drive")))
        .filter(|root| root.is_dir())
        .map(|root| DriveFolder { root, account: None })
        .collect()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_candidates() -> Vec<DriveFolder> {
    // Google ships no Drive for desktop here; `WORDCRAFT_GOOGLE_DRIVE_DIR` names a synced folder.
    Vec::new()
}

/// The Drive folders in a macOS `CloudStorage` folder: one `GoogleDrive-<account>` per signed-in
/// account, sorted so the same one is chosen every time.
pub(crate) fn in_cloud_storage(cloud_storage: &Path) -> Vec<DriveFolder> {
    let Ok(entries) = std::fs::read_dir(cloud_storage) else { return Vec::new() };
    let mut found: Vec<DriveFolder> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let account = name.strip_prefix("GoogleDrive-")?.to_string();
            let root = my_drive(&entry.path())?;
            Some(DriveFolder { root, account: (!account.is_empty()).then_some(account) })
        })
        .collect();
    found.sort_by(|a, b| a.root.cmp(&b.root));
    found
}

/// My Drive inside a Drive for desktop mount: `My Drive` itself, or in another interface language
/// the one folder that is not Shared drives, Other computers or a hidden one.
fn my_drive(mount: &Path) -> Option<PathBuf> {
    let english = mount.join("My Drive");
    if english.is_dir() {
        return Some(english);
    }
    let skip = ["Shared drives", "Other computers"];
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(mount)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !name.starts_with('.') && !skip.contains(&name.as_str())
        })
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs.into_iter().next()
}

// ---------------------------------------------------------------- where a document is

/// `path` made absolute with every `.` and `..` resolved by its text alone.
fn lexical(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Where `path` really is: links followed where it exists, else its folder's real place with its
/// name on the end (a document not saved yet), else its text resolved.
fn resolve(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let plain = lexical(path);
    match (plain.parent().and_then(|p| std::fs::canonicalize(p).ok()), plain.file_name()) {
        (Some(dir), Some(name)) => dir.join(name),
        _ => plain,
    }
}

/// Whether `path` is inside `root`, judged by where both really are, so a relative path, a `..`
/// or a link is not taken at its word.
pub fn contains(root: &Path, path: &Path) -> bool {
    resolve(path).starts_with(resolve(root))
}

/// Whether the document at `path` is in the Drive folder.
pub fn holds(path: &Path) -> bool {
    folder().is_some_and(|f| contains(&f.root, path))
}

/// The folder a document is in, below My Drive, with ` › ` between levels ("" for My Drive).
pub fn folder_below(root: &Path, path: &Path) -> String {
    let parent = path.parent().unwrap_or(path);
    parent.strip_prefix(root).map(|rel| rel.iter().map(|c| c.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" › ")).unwrap_or_default()
}

// ---------------------------------------------------------------- the documents in it

/// The word-processing documents the Drive list shows: Word's, OpenDocument's, RTF and Markdown.
/// Narrower than File › Open's filter on purpose: a Drive also holds plain text, web pages and
/// data files that WordCraft can open but nobody means by "my documents". Browse Google Drive…
/// still offers everything.
const LISTED_EXTENSIONS: &[&str] = &["doc", "docm", "docx", "dot", "dotm", "dotx", "fodt", "md", "odt", "ott", "rtf"];

/// The extensions the Drive list shows, as far as File › Open can open them.
fn document_extensions() -> Vec<String> {
    let openable: Vec<String> =
        crate::file_dialogs::open_filters("document").iter().flat_map(|(_, exts)| exts.iter()).map(|e| e.to_ascii_lowercase()).collect();
    LISTED_EXTENSIONS.iter().filter(|e| openable.iter().any(|o| o == *e)).map(|e| (*e).to_string()).collect()
}

/// The documents under `root`, most recently changed first, at most `limit` of them. Hidden
/// files and folders and Word's lock files are skipped, and the walk stops at [`SCAN_DEPTH`]
/// levels and [`SCAN_BUDGET`] entries. Reading a folder's listing does not download any file's
/// contents, so this is safe on a Drive that keeps its files online only.
pub fn scan(root: &Path, limit: usize) -> Vec<DriveDocument> {
    let extensions = document_extensions();
    let mut found = Vec::new();
    let mut budget = SCAN_BUDGET;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.starts_with("~$") {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if depth + 1 < SCAN_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            let ext = Path::new(&name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if !extensions.contains(&ext) {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
            let path = entry.path();
            found.push(DriveDocument { folder: folder_below(root, &path), path, name, modified });
        }
    }
    found.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.cmp(&b.name)));
    found.truncate(limit);
    found
}

/// The recent-documents list as the Open page last read it.
#[cfg(not(target_arch = "wasm32"))]
struct Listing {
    root: PathBuf,
    read_at: Instant,
    reading: bool,
    documents: Vec<DriveDocument>,
}

#[cfg(not(target_arch = "wasm32"))]
static LISTING: Mutex<Option<Listing>> = Mutex::new(None);

/// The Drive's recent documents for the Open page, and whether they are still being read. A list
/// older than [`RESCAN`] (or for another folder) is read again on a worker, which repaints the
/// window when it is done; the frame never waits for the disk.
#[cfg(not(target_arch = "wasm32"))]
pub fn recent_documents(root: &Path, ctx: &egui::Context) -> (Vec<DriveDocument>, bool) {
    let Ok(mut listing) = LISTING.lock() else { return (Vec::new(), false) };
    let stale = listing.as_ref().is_none_or(|l| l.root != root || (!l.reading && l.read_at.elapsed() > RESCAN));
    if stale {
        let keep = listing.as_ref().filter(|l| l.root == root).map(|l| l.documents.clone()).unwrap_or_default();
        *listing = Some(Listing { root: root.to_path_buf(), read_at: Instant::now(), reading: true, documents: keep });
        let (root, ctx) = (root.to_path_buf(), ctx.clone());
        let spawned = std::thread::Builder::new().name("wordcraft-drive-scan".into()).spawn(move || {
            let documents = scan(&root, LISTED);
            if let Ok(mut listing) = LISTING.lock()
                && let Some(l) = listing.as_mut()
                && l.root == root
            {
                l.documents = documents;
                l.reading = false;
                l.read_at = Instant::now();
            }
            ctx.request_repaint();
        });
        if spawned.is_err()
            && let Some(l) = listing.as_mut()
        {
            l.reading = false;
        }
    }
    listing.as_ref().map_or((Vec::new(), false), |l| (l.documents.clone(), l.reading))
}

/// Forgets the listing, so the next visit to the Open page reads the folder again (after a save
/// into Drive, say).
pub fn forget_listing() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(mut listing) = LISTING.lock() {
        *listing = None;
    }
}

/// What `ui.drive.status` answers: whether Drive is here, where, whose, and whether the document
/// in this window is in it.
pub fn status_json(document: Option<&Path>) -> serde_json::Value {
    match folder() {
        Some(f) => serde_json::json!({
            "available": true,
            "folder": f.root.to_string_lossy(),
            "account": f.account,
            "documentInDrive": document.is_some_and(|p| contains(&f.root, p)),
        }),
        None => serde_json::json!({"available": false, "documentInDrive": false, "reason": UNAVAILABLE}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wordcraft-drive-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One `GoogleDrive-<account>` folder per signed-in account is found, its My Drive is the
    /// root and the account comes from the folder's name; other providers' folders are not Drive.
    #[test]
    fn cloud_storage_finds_each_drive_account_and_nothing_else() {
        let storage = temp("storage");
        std::fs::create_dir_all(storage.join("GoogleDrive-a@example.com/My Drive")).unwrap();
        std::fs::create_dir_all(storage.join("OneDrive-Personal/Documents")).unwrap();
        let found = in_cloud_storage(&storage);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].root.ends_with("My Drive"));
        assert_eq!(found[0].account.as_deref(), Some("a@example.com"));
    }

    /// In another interface language My Drive has another name: the one folder that is not Shared
    /// drives, Other computers or hidden is taken instead.
    #[test]
    fn my_drive_is_found_under_a_translated_name() {
        let storage = temp("translated");
        let mount = storage.join("GoogleDrive-b@example.com");
        for dir in ["Mon Drive", "Shared drives", ".shortcut-targets-by-id"] {
            std::fs::create_dir_all(mount.join(dir)).unwrap();
        }
        let found = in_cloud_storage(&storage);
        assert!(found.first().is_some_and(|f| f.root.ends_with("Mon Drive")), "{found:?}");
    }

    /// The scan lists documents newest first, skips other files, hidden folders and lock files,
    /// and names each one's folder below My Drive.
    #[test]
    fn scan_lists_documents_newest_first_and_skips_the_rest() {
        let root = temp("scan");
        touch(&root.join("old.docx"));
        std::thread::sleep(Duration::from_millis(1100));
        touch(&root.join("Work/Reports/new.docx"));
        touch(&root.join("photo.jpg"));
        touch(&root.join(".hidden/secret.docx"));
        touch(&root.join("~$new.docx"));
        let docs = scan(&root, LISTED);
        let names: Vec<&str> = docs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["new.docx", "old.docx"], "{docs:?}");
        assert!(docs[0].modified >= docs[1].modified, "newest first");
        assert_eq!(docs[0].folder, "Work › Reports");
        assert_eq!(docs[1].folder, "");
    }

    /// A document is in Drive only when it is really under the Drive folder: a path that climbs
    /// out with `..`, or a document not saved yet beside the folder, is outside.
    #[test]
    fn contains_judges_by_the_real_location() {
        let root = temp("contains");
        touch(&root.join("Notes/a.docx"));
        assert!(contains(&root, &root.join("Notes/a.docx")));
        assert!(contains(&root, &root.join("Notes/not-saved-yet.docx")), "a new name in a Drive folder is in Drive");
        assert!(!contains(&root, &root.join("Notes/../../elsewhere.docx")), "a path that climbs out is outside");
        assert!(!contains(&root.join("Notes"), &root.join("a-sibling.docx")));
    }
}
