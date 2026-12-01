//! Voice profiles for the private build.
//!
//! A profile is how you write: notes you type yourself ("short sentences, no jargon, British
//! spelling") and what it has learned from your choices on AI changes, which are:
//!
//! | Choice | Recorded when |
//! | --- | --- |
//! | Kept | you accept an AI change as it was proposed |
//! | Edited | you accept an AI change after changing its words |
//! | Rejected | you reject an AI change |
//!
//! Only changes by an AI provider's name are learned from; your own and other people's tracked
//! changes never are. The active profile goes with every AI rewrite as a description of your
//! voice ([`style`]). You can view, edit, switch off learning for, reset or delete a profile
//! (`voice.*` commands, the AI pane's Voice part).
//!
//! Profiles are kept in `voice.json` in the settings folder, on this computer only. Learned
//! examples hold short snippets (at most [`MAX_SNIPPET`] characters, [`MAX_EXAMPLES`] per
//! profile) of the text you accepted or rejected: reset a profile to remove them. Nothing here
//! is logged.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordcraft_engine::cmd::fork::{self, After, call};
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Session};

/// Most examples a profile keeps (the oldest go first).
pub const MAX_EXAMPLES: usize = 40;
/// Longest snippet of text an example keeps, in characters.
pub const MAX_SNIPPET: usize = 160;
/// Longest notes a profile takes, in characters.
pub const MAX_NOTES: usize = 4000;
/// At most this many proposals are remembered to tell an edited change from a kept one.
const MAX_PROPOSALS: usize = 2000;
/// At most this many examples are sent with a rewrite.
const EXAMPLES_SENT: usize = 12;

/// What you did with an AI change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Choice {
    Kept,
    Edited,
    Rejected,
}

/// One learned choice: the text before, what the AI proposed, and (edited) what you kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Example {
    pub choice: Choice,
    pub author: String,
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub proposed: String,
    #[serde(default)]
    pub after: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Profile {
    pub name: String,
    /// Your own description of your voice.
    pub notes: String,
    /// Learn from your choices (off: the profile stays as it is).
    pub learn: bool,
    pub kept: u32,
    pub edited: u32,
    pub rejected: u32,
    pub examples: Vec<Example>,
}

impl Default for Profile {
    fn default() -> Self {
        Profile::named("My voice")
    }
}

impl Profile {
    pub fn named(name: &str) -> Self {
        Profile { name: name.into(), notes: String::new(), learn: true, kept: 0, edited: 0, rejected: 0, examples: Vec::new() }
    }

    /// Forget everything learned (counts and examples); `notes` too with `notes`.
    pub fn reset(&mut self, notes: bool) {
        *self = Profile {
            name: std::mem::take(&mut self.name),
            notes: if notes { String::new() } else { std::mem::take(&mut self.notes) },
            learn: self.learn,
            ..Profile::named("")
        };
    }

    fn record(&mut self, e: Example) {
        match e.choice {
            Choice::Kept => self.kept += 1,
            Choice::Edited => self.edited += 1,
            Choice::Rejected => self.rejected += 1,
        }
        self.examples.push(e);
        if self.examples.len() > MAX_EXAMPLES {
            let extra = self.examples.len() - MAX_EXAMPLES;
            self.examples.drain(..extra);
        }
    }

    /// The description of this voice sent with a rewrite, or `None` when there is nothing yet.
    pub fn style(&self) -> Option<String> {
        let mut out = String::new();
        if !self.notes.trim().is_empty() {
            out.push_str("The writer describes their voice:\n");
            out.push_str(self.notes.trim());
            out.push('\n');
        }
        let recent: Vec<&Example> = self.examples.iter().rev().take(EXAMPLES_SENT).collect();
        if !recent.is_empty() {
            out.push_str("\nHow they treated earlier AI suggestions (move toward what they kept and edited to; avoid what they rejected):\n");
            for e in recent.iter().rev() {
                let line = match e.choice {
                    Choice::Kept => format!("- Kept: \"{}\" → \"{}\"", e.before, e.proposed),
                    Choice::Edited => format!("- Edited: you suggested \"{}\"; they changed it to \"{}\"", e.proposed, e.after),
                    Choice::Rejected => format!("- Rejected: \"{}\" → \"{}\" (they kept \"{}\")", e.before, e.proposed, e.before),
                };
                out.push_str(&line);
                out.push('\n');
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// Every profile, which is active, and the AI authors whose changes are learned from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Voices {
    pub profiles: Vec<Profile>,
    pub active: usize,
    /// Names AI providers have written changes under ("Claude", "Grok").
    pub ai_authors: Vec<String>,
}

impl Default for Voices {
    fn default() -> Self {
        Voices { profiles: vec![Profile::default()], active: 0, ai_authors: Vec::new() }
    }
}

impl Voices {
    /// `voice.json` in the settings folder.
    pub fn file() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("voice.json"))
    }

    pub fn load() -> Self {
        Self::file().and_then(|f| Self::load_from(&f).ok()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut v: Voices = serde_json::from_str(&text).map_err(std::io::Error::other)?;
        v.fix();
        Ok(v)
    }

    /// Write `path` whole or not at all.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    /// At least one profile, and `active` names one.
    fn fix(&mut self) {
        if self.profiles.is_empty() {
            self.profiles.push(Profile::default());
        }
        self.active = self.active.min(self.profiles.len() - 1);
    }

    pub fn active(&self) -> &Profile {
        &self.profiles[self.active.min(self.profiles.len().saturating_sub(1))]
    }

    fn active_mut(&mut self) -> &mut Profile {
        let i = self.active.min(self.profiles.len().saturating_sub(1));
        &mut self.profiles[i]
    }
}

struct State {
    voices: Voices,
    /// Where to save (`None`: not saved, as in tests).
    path: Option<PathBuf>,
    /// Recent AI proposals: (author, text before, text proposed).
    proposals: Vec<(String, String, String)>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let mut guard = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.as_mut().map(f)
}

fn save(st: &State) {
    if let Some(path) = &st.path {
        // A profile that can't be saved still works for this session.
        let _ = st.voices.save_to(path);
    }
}

/// Starts voice profiles: `voices` as loaded, saved to `path` after every change. Registers the
/// `voice.*` commands and the observer that learns from accepting and rejecting AI changes, for
/// sessions made after this call.
pub fn install(mut voices: Voices, path: Option<PathBuf>) {
    voices.fix();
    let mut guard = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(State { voices, path, proposals: Vec::new() });
    drop(guard);
    fork::register(specs());
    fork::observe(observer);
}

/// A copy of every profile.
pub fn voices() -> Voices {
    with_state(|st| st.voices.clone()).unwrap_or_default()
}

/// The active profile's description for a rewrite (see [`Profile::style`]).
pub fn style() -> Option<String> {
    with_state(|st| st.voices.active().style()).flatten()
}

/// Names `authors` as AI providers whose changes are learned from.
pub fn add_ai_authors<'a>(authors: impl IntoIterator<Item = &'a str>) {
    with_state(|st| {
        let mut changed = false;
        for a in authors {
            let a = a.trim();
            if !a.is_empty() && !st.voices.ai_authors.iter().any(|k| k == a) {
                st.voices.ai_authors.push(a.to_string());
                changed = true;
            }
        }
        if changed {
            save(st);
        }
    });
}

/// Records what `author` just proposed, as (text before, text proposed) pairs, so accepting a
/// change whose words you edited first is learned as an edit.
pub fn note_proposals(author: &str, pairs: impl IntoIterator<Item = (String, String)>) {
    add_ai_authors([author]);
    with_state(|st| {
        for (before, proposed) in pairs {
            st.proposals.push((author.to_string(), snippet(&before), snippet(&proposed)));
        }
        if st.proposals.len() > MAX_PROPOSALS {
            let extra = st.proposals.len() - MAX_PROPOSALS;
            st.proposals.drain(..extra);
        }
    });
}

fn snippet(text: &str) -> String {
    let t = text.trim();
    match t.char_indices().nth(MAX_SNIPPET) {
        Some((i, _)) => format!("{}…", &t[..i]),
        None => t.to_string(),
    }
}

// ---------------------------------------------------------------- learning

const WATCHED: [&str; 6] =
    ["review.accept", "review.reject", "review.acceptAll", "review.rejectAll", "review.acceptByAuthor", "review.rejectByAuthor"];

/// One tracked insertion or deletion by an AI author, as the Reviewing pane lists it.
#[derive(Clone, Debug, PartialEq)]
struct AiChange {
    author: String,
    insert: bool,
    text: String,
    start: Value,
    end: Value,
}

fn ai_changes(s: &mut Session, authors: &[String]) -> Vec<AiChange> {
    let Ok(Value::Array(list)) = call(s, "review.changes", &json!({})) else { return Vec::new() };
    list.into_iter()
        .filter_map(|c| {
            let author = c.get("author")?.as_str()?.to_string();
            let kind = c.get("kind")?.as_str()?;
            if !authors.contains(&author) || !matches!(kind, "insert" | "delete") {
                return None;
            }
            Some(AiChange {
                author,
                insert: kind == "insert",
                text: c.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
                start: c.get("start").cloned().unwrap_or(Value::Null),
                end: c.get("end").cloned().unwrap_or(Value::Null),
            })
        })
        .collect()
}

fn observer(s: &mut Session, id: &str, _: &Value) -> Option<After> {
    if !WATCHED.contains(&id) {
        return None;
    }
    let authors = with_state(|st| st.voices.active().learn.then(|| st.voices.ai_authors.clone())).flatten()?;
    if authors.is_empty() {
        return None;
    }
    let before = ai_changes(s, &authors);
    if before.is_empty() {
        return None;
    }
    let accepted = id.contains("accept");
    Some(Box::new(move |s: &mut Session, result: &Result<Value, CmdError>| {
        if result.is_err() {
            return;
        }
        let mut still = ai_changes(s, &authors);
        // The changes the command resolved: those no longer listed (positions move, so they are
        // matched by author, kind and text).
        let mut gone = Vec::new();
        for c in before {
            match still.iter().position(|k| k.author == c.author && k.insert == c.insert && k.text == c.text) {
                Some(i) => drop(still.remove(i)),
                None => gone.push(c),
            }
        }
        learn(&gone, accepted);
    }))
}

/// Learns from resolved changes: a deletion right before an insertion by the same author is one
/// replacement.
fn learn(gone: &[AiChange], accepted: bool) {
    let mut i = 0;
    let mut found = Vec::new();
    while i < gone.len() {
        let c = &gone[i];
        // A replacement is an insertion and a deletion side by side, in either order.
        let pair =
            gone.get(i + 1).filter(|n| n.insert != c.insert && n.author == c.author && (n.start == c.end || c.start == n.end || n.start == c.start));
        let (before, proposed) = match pair {
            Some(n) => {
                i += 1;
                let (del, ins) = if c.insert { (n, c) } else { (c, n) };
                (del.text.clone(), ins.text.clone())
            }
            None if c.insert => (String::new(), c.text.clone()),
            None => (c.text.clone(), String::new()),
        };
        found.push((c.author.clone(), snippet(&before), snippet(&proposed)));
        i += 1;
    }
    with_state(|st| {
        if !st.voices.active().learn {
            return;
        }
        for (author, before, now) in found {
            let example = if !accepted {
                Example { choice: Choice::Rejected, author, before, proposed: now, after: String::new() }
            } else if let Some(k) = st.proposals.iter().position(|(a, _, p)| *a == author && *p == now) {
                st.proposals.remove(k);
                Example { choice: Choice::Kept, author, before, proposed: now, after: String::new() }
            } else if let Some(k) = closest(&st.proposals, &author, &now) {
                let (_, _, proposed) = st.proposals.remove(k);
                Example { choice: Choice::Edited, author, before, proposed, after: now }
            } else {
                Example { choice: Choice::Kept, author, before, proposed: now, after: String::new() }
            };
            st.voices.active_mut().record(example);
        }
        save(st);
    });
}

/// The proposal by `author` most like `text` (shared start and end), if at least half alike.
fn closest(proposals: &[(String, String, String)], author: &str, text: &str) -> Option<usize> {
    let alike = |p: &str| {
        let (a, b): (Vec<char>, Vec<char>) = (p.chars().collect(), text.chars().collect());
        let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let tail = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
        let shared = (head + tail).min(a.len().min(b.len()));
        shared as f64 / a.len().max(b.len()).max(1) as f64
    };
    proposals
        .iter()
        .enumerate()
        .filter(|(_, (a, _, p))| a == author && !p.is_empty())
        .map(|(i, (_, _, p))| (i, alike(p)))
        .filter(|&(_, score)| score >= 0.5)
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .map(|(i, _)| i)
}

// ---------------------------------------------------------------- commands

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("voice.profiles", "Voice Profiles", "AI › Voice", |_, _| Ok(listing())).pure(),
        CommandSpec::new("voice.update", "Edit Voice Profile", "AI › Voice", update)
            .pure()
            .params(r#"{"profile"?: index (default: the active one), "name"?: string, "notes"?: string, "learn"?: bool}"#),
        CommandSpec::new("voice.reset", "Reset Voice Profile", "AI › Voice", reset)
            .pure()
            .params(r#"{"profile"?: index, "notes"?: bool (also clear your notes; default false)}"#),
        CommandSpec::new("voice.forget", "Forget Example", "AI › Voice", forget).pure().params(r#"{"profile"?: index, "example": index}"#),
        CommandSpec::new("voice.add", "New Voice Profile", "AI › Voice", add).pure().params(r#"{"name": string} (becomes the active profile)"#),
        CommandSpec::new("voice.remove", "Delete Voice Profile", "AI › Voice", remove).pure().params(r#"{"profile": index} (not the last one)"#),
        CommandSpec::new("voice.activate", "Use Voice Profile", "AI › Voice", activate).pure().params(r#"{"profile": index}"#),
    ]
}

fn listing() -> Value {
    let v = voices();
    json!({"active": v.active, "profiles": v.profiles, "aiAuthors": v.ai_authors})
}

fn index(v: &Value, key: &str, voices: &Voices, default: Option<usize>) -> Result<usize, CmdError> {
    match v.get(key) {
        None | Some(Value::Null) => default.ok_or_else(|| CmdError::Params(format!("`{key}` is required"))),
        Some(x) => match x.as_u64() {
            Some(i) if (i as usize) < voices.profiles.len() => Ok(i as usize),
            _ => Err(CmdError::Params(format!("`{key}`: a profile index below {}", voices.profiles.len()))),
        },
    }
}

fn name_param(v: &Value) -> Result<Option<String>, CmdError> {
    match v.get("name") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(n)) if !n.trim().is_empty() && n.chars().count() <= 80 && !n.chars().any(char::is_control) => {
            Ok(Some(n.trim().to_string()))
        }
        Some(_) => Err(CmdError::Params("`name`: 1–80 plain characters".into())),
    }
}

/// Runs `f` on the state, saves, and answers with the listing.
fn change(f: impl FnOnce(&mut Voices) -> Result<(), CmdError>) -> CmdResult {
    with_state(|st| {
        f(&mut st.voices)?;
        save(st);
        Ok(())
    })
    .unwrap_or_else(|| Err(CmdError::Failed("voice profiles aren't set up in this program".into())))?;
    Ok(listing())
}

fn update(_: &mut Session, v: &Value) -> CmdResult {
    let name = name_param(v)?;
    let notes = match v.get("notes") {
        None | Some(Value::Null) => None,
        Some(Value::String(n)) if n.chars().count() <= MAX_NOTES => Some(n.clone()),
        Some(_) => return Err(CmdError::Params(format!("`notes`: text of at most {MAX_NOTES} characters"))),
    };
    let learn = match v.get("learn") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(CmdError::Params("`learn`: true or false".into())),
    };
    change(|voices| {
        let i = index(v, "profile", voices, Some(voices.active))?;
        let p = &mut voices.profiles[i];
        if let Some(n) = name {
            p.name = n;
        }
        if let Some(n) = notes {
            p.notes = n;
        }
        if let Some(l) = learn {
            p.learn = l;
        }
        Ok(())
    })
}

fn reset(_: &mut Session, v: &Value) -> CmdResult {
    let notes = v.get("notes").and_then(Value::as_bool).unwrap_or(false);
    change(|voices| {
        let i = index(v, "profile", voices, Some(voices.active))?;
        voices.profiles[i].reset(notes);
        Ok(())
    })
}

fn forget(_: &mut Session, v: &Value) -> CmdResult {
    change(|voices| {
        let i = index(v, "profile", voices, Some(voices.active))?;
        let p = &mut voices.profiles[i];
        let k = v.get("example").and_then(Value::as_u64).map(|k| k as usize).filter(|k| *k < p.examples.len());
        let k = k.ok_or_else(|| CmdError::Params(format!("`example`: an index below {}", p.examples.len())))?;
        p.examples.remove(k);
        Ok(())
    })
}

fn add(_: &mut Session, v: &Value) -> CmdResult {
    let name = name_param(v)?.ok_or_else(|| CmdError::Params("`name` is required".into()))?;
    change(|voices| {
        if voices.profiles.len() >= 50 {
            return Err(CmdError::Failed("at most 50 voice profiles".into()));
        }
        voices.profiles.push(Profile::named(&name));
        voices.active = voices.profiles.len() - 1;
        Ok(())
    })
}

fn remove(_: &mut Session, v: &Value) -> CmdResult {
    change(|voices| {
        let i = index(v, "profile", voices, None)?;
        if voices.profiles.len() == 1 {
            return Err(CmdError::Failed("the last voice profile can be reset, not deleted".into()));
        }
        voices.profiles.remove(i);
        if voices.active >= i && voices.active > 0 {
            voices.active -= 1;
        }
        Ok(())
    })
}

fn activate(_: &mut Session, v: &Value) -> CmdResult {
    change(|voices| {
        voices.active = index(v, "profile", voices, None)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One process-wide state: tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let guard = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        install(Voices::default(), None);
        guard
    }

    fn session(text: &str) -> Session {
        let mut s = Session::new(wordcraft_doc::Document::from_text(text));
        s.author = "Robert".into();
        s
    }

    fn pos(off: usize) -> Value {
        json!({"block": 0, "off": off})
    }

    /// "The quick fox." with "quick" replaced by `text` as Claude's tracked change; Claude
    /// proposed `proposed`.
    fn ai_edit(s: &mut Session, text: &str, proposed: &str) {
        note_proposals("Claude", [("quick".to_string(), proposed.to_string())]);
        s.run("review.replaceRange", &json!({"anchor": pos(4), "focus": pos(9), "text": text, "author": "Claude"})).unwrap();
    }

    #[test]
    fn rejecting_accepting_and_editing_are_learned_and_shape_the_style() {
        let _turn = fresh();
        let mut s = session("The quick fox.");
        ai_edit(&mut s, "slow", "slow");
        s.run("review.rejectByAuthor", &json!({"author": "Claude"})).unwrap();
        ai_edit(&mut s, "speedy", "speedy");
        s.run("review.acceptAll", &json!({})).unwrap();
        let mut s = session("The quick fox.");
        ai_edit(&mut s, "rapid one", "rapid");
        s.run("review.acceptByAuthor", &json!({"author": "Claude"})).unwrap();

        let p = voices().active().clone();
        assert_eq!((p.rejected, p.kept, p.edited), (1, 1, 1), "{:?}", p.examples);
        assert_eq!(
            p.examples[0],
            Example { choice: Choice::Rejected, author: "Claude".into(), before: "quick".into(), proposed: "slow".into(), after: String::new() }
        );
        assert_eq!(p.examples[2].choice, Choice::Edited);
        assert_eq!((p.examples[2].proposed.as_str(), p.examples[2].after.as_str()), ("rapid", "rapid one"));
        let style = style().unwrap();
        assert!(style.contains("Rejected: \"quick\" → \"slow\"") && style.contains("they changed it to \"rapid one\""), "{style}");
    }

    #[test]
    fn other_authors_and_switched_off_learning_teach_nothing() {
        let _turn = fresh();
        add_ai_authors(["Claude"]);
        let mut s = session("The quick fox.");
        s.run("review.replaceRange", &json!({"anchor": pos(4), "focus": pos(9), "text": "slow", "author": "Pat"})).unwrap();
        s.run("review.rejectAll", &json!({})).unwrap();
        assert!(voices().active().examples.is_empty());

        s.run("voice.update", &json!({"learn": false})).unwrap();
        ai_edit(&mut s, "slow", "slow");
        s.run("review.rejectAll", &json!({})).unwrap();
        assert!(voices().active().examples.is_empty());
    }

    #[test]
    fn profiles_can_be_edited_switched_reset_and_deleted() {
        let _turn = fresh();
        let mut s = session("Text.");
        s.run("voice.update", &json!({"notes": "Short sentences. British spelling."})).unwrap();
        assert!(style().unwrap().contains("British spelling"));
        s.run("voice.add", &json!({"name": "Formal letters"})).unwrap();
        assert_eq!(voices().active, 1);
        assert!(style().is_none(), "a new profile starts empty");
        s.run("voice.activate", &json!({"profile": 0})).unwrap();
        s.run("voice.reset", &json!({})).unwrap();
        assert!(voices().active().notes.contains("British"), "reset keeps notes unless asked");
        s.run("voice.reset", &json!({"notes": true})).unwrap();
        assert!(voices().active().notes.is_empty());
        s.run("voice.remove", &json!({"profile": 1})).unwrap();
        assert!(s.run("voice.remove", &json!({"profile": 0})).is_err(), "the last profile stays");
        assert!(s.run("voice.update", &json!({"name": ""})).is_err());
    }

    #[test]
    fn profiles_round_trip_through_their_file_and_snippets_are_cut() {
        let dir = std::env::temp_dir().join(format!("wc-voice-{}", std::process::id()));
        let path = dir.join("voice.json");
        let mut v = Voices::default();
        v.profiles[0].notes = "Plain words.".into();
        v.profiles[0].record(Example { choice: Choice::Kept, author: "Grok".into(), before: "a".into(), proposed: "b".into(), after: String::new() });
        v.save_to(&path).unwrap();
        assert_eq!(Voices::load_from(&path).unwrap(), v);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(snippet(&"x".repeat(500)).chars().count(), MAX_SNIPPET + 1);
        let mut p = Profile::default();
        for _ in 0..(MAX_EXAMPLES + 5) {
            p.record(Example { choice: Choice::Kept, author: "A".into(), before: String::new(), proposed: String::new(), after: String::new() });
        }
        assert_eq!(p.examples.len(), MAX_EXAMPLES);
        assert_eq!(p.kept as usize, MAX_EXAMPLES + 5);
    }
}
