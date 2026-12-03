//! Story tools for the private build.
//!
//! - **Corkboard**: every heading (chapter, scene) is a card with its first lines, its length,
//!   and a note, a colour and a status you give it. Moving a card moves the heading and
//!   everything under it, past the card before or after it at the same level (one undo step).
//! - **Story notes**: characters, places, things and other notes (name, description, tags).
//! - **Writing goals**: a target length and deadline for this document, a daily word goal, and
//!   the streak of days you met it.
//!
//! Cards' notes, story notes and the document's goal are saved **in the document**, as custom
//! document properties (`WordCraftStory.0`, `.1`… of at most 250 characters each, which Word
//! keeps as they are), so they travel with the `.docx`. Daily word counts and the daily goal are
//! the writer's own, in `writing.json` in the settings folder.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordcraft_doc::{Block, Document, StoryRef};
use wordcraft_engine::cmd::fork::{self, After};
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Session};

/// The custom property names' start, and the longest piece kept in one.
const PROP: &str = "WordCraftStory.";
const CHUNK: usize = 250;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Card {
    /// The heading it belongs to, by text.
    pub title: String,
    pub note: String,
    /// `#RRGGBB`, or empty.
    pub color: String,
    /// "idea", "draft", "revised", "done", or anything.
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    /// character, place, thing, note.
    pub kind: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Goal {
    pub target_words: Option<u32>,
    /// `YYYY-MM-DD`.
    pub deadline: Option<String>,
}

/// What the document keeps about its story.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StoryData {
    pub cards: Vec<Card>,
    pub entries: Vec<Entry>,
    pub goal: Goal,
}

/// The story data kept in `doc` (none: empty).
pub fn read(doc: &Document) -> StoryData {
    let mut text = String::new();
    for i in 0.. {
        match doc.custom_prop(&format!("{PROP}{i}")) {
            Some(part) => text.push_str(part),
            None => break,
        }
    }
    serde_json::from_str(&text).unwrap_or_default()
}

/// Keeps `data` in `doc`, replacing what was there.
pub fn write(doc: &mut Document, data: &StoryData) {
    let mut i = 0;
    while doc.remove_custom_prop(&format!("{PROP}{i}")) {
        i += 1;
    }
    if *data == StoryData::default() {
        return;
    }
    let text = serde_json::to_string(data).unwrap_or_default();
    let mut start = 0;
    let mut n = 0;
    while start < text.len() {
        let mut end = (start + CHUNK).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        doc.set_custom_prop(&format!("{PROP}{n}"), &text[start..end]);
        start = end;
        n += 1;
    }
}

// ---------------------------------------------------------------- corkboard

/// A heading as a card: where it is, and what's under it until the next heading at its level
/// or above.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CardView {
    /// Body block index of the heading, and one past the section's last block.
    pub start: usize,
    pub end: usize,
    pub level: u8,
    pub title: String,
    pub words: usize,
    /// The section's first words.
    pub synopsis: String,
    pub note: String,
    pub color: String,
    pub status: String,
}

fn heading_level(doc: &Document, b: &Block) -> Option<u8> {
    let p = b.as_para()?;
    doc.styles.resolve_para(&p.props).outline_level.filter(|l| *l < 9).map(|l| l + 1)
}

/// The cards of headings up to `max_level`, in order.
pub fn cards(doc: &Document, max_level: u8) -> Vec<CardView> {
    let data = read(doc);
    let levels: Vec<Option<u8>> = doc.body.iter().map(|b| heading_level(doc, b)).collect();
    let mut out = Vec::new();
    for (i, level) in levels.iter().enumerate() {
        let Some(level) = *level else { continue };
        if level > max_level {
            continue;
        }
        let end = (i + 1..levels.len()).find(|&j| levels[j].is_some_and(|l| l <= level)).unwrap_or(levels.len());
        let title = doc.body[i].as_para().map(|p| p.plain_text().trim().to_string()).unwrap_or_default();
        let body: String = doc.body[i + 1..end].iter().filter_map(|b| b.as_para()).map(|p| p.plain_text()).collect::<Vec<_>>().join(" ");
        let words = body.split_whitespace().count();
        let synopsis: String = body.split_whitespace().take(30).collect::<Vec<_>>().join(" ");
        let card = data.cards.iter().find(|c| c.title == title).cloned().unwrap_or_default();
        out.push(CardView { start: i, end, level, title, words, synopsis, note: card.note, color: card.color, status: card.status });
    }
    out
}

/// Moves card `index` (of [`cards`] with `max_level`) past its neighbour at the same level:
/// `up` before the one before it, otherwise after the one after it. `false`: nothing to pass.
pub fn move_card(doc: &mut Document, max_level: u8, index: usize, up: bool) -> bool {
    let list = cards(doc, max_level);
    let Some(me) = list.get(index) else { return false };
    // The neighbour: the nearest card at the same level with no higher-level heading between.
    let neighbour = if up {
        list[..index].iter().rev().take_while(|c| c.level >= me.level).find(|c| c.level == me.level)
    } else {
        list[index + 1..].iter().take_while(|c| c.level >= me.level).find(|c| c.level == me.level)
    };
    let Some(other) = neighbour else { return false };
    let (first, second) = if up { (other, me) } else { (me, other) };
    // first.start..second.start, then second.start..second.end: swap the two runs.
    let (a, b, c) = (first.start, second.start, second.end);
    doc.body[a..c].rotate_left(b - a);
    true
}

// ---------------------------------------------------------------- goals and streaks

/// Daily writing, kept in `writing.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Writing {
    /// Words a day to keep the streak going.
    pub daily: u32,
    /// Words written each day (`YYYY-MM-DD`), across documents.
    pub days: BTreeMap<String, u64>,
    /// Each document's count at the start of the day it was last counted: (date, words), and
    /// what it added that day.
    pub starts: BTreeMap<String, (String, u64, u64)>,
}

impl Default for Writing {
    fn default() -> Self {
        Writing { daily: 500, days: BTreeMap::new(), starts: BTreeMap::new() }
    }
}

struct State {
    writing: Writing,
    path: Option<PathBuf>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let mut g = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    g.as_mut().map(f)
}

impl Writing {
    pub fn file() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("writing.json"))
    }

    pub fn load() -> Self {
        Self::file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Counts `words` for document `key` on `day`: what it gained since the day began (never
    /// below nothing: deleting doesn't undo a day's writing).
    pub fn count(&mut self, key: &str, day: &str, words: u64) {
        let entry = self.starts.entry(key.to_string()).or_insert_with(|| (day.to_string(), words, 0));
        if entry.0 != day {
            *entry = (day.to_string(), words, 0);
        }
        let gained = words.saturating_sub(entry.1);
        let before = entry.2;
        entry.2 = before.max(gained);
        let add = entry.2 - before;
        *self.days.entry(day.to_string()).or_insert(0) += add;
    }

    /// Days in a row the daily goal was met, ending `today` (or yesterday, while today is still
    /// short), and the longest run.
    pub fn streak(&self, today: &str) -> (u32, u32) {
        let goal = u64::from(self.daily.max(1));
        let met = |d: &str| self.days.get(d).is_some_and(|w| *w >= goal);
        let mut day = if met(today) { today.to_string() } else { shift(today, -1) };
        let mut current = 0;
        while met(&day) {
            current += 1;
            day = shift(&day, -1);
        }
        let mut best = 0;
        let mut run = 0;
        let mut prev: Option<String> = None;
        for (d, w) in &self.days {
            if *w >= goal {
                run = if prev.as_deref().is_some_and(|p| shift(p, 1) == *d) { run + 1 } else { 1 };
                prev = Some(d.clone());
                best = best.max(run);
            }
        }
        (current, best.max(current))
    }
}

/// `YYYY-MM-DD` for unix days (Howard Hinnant's civil-from-days).
pub fn date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn days_of(date_s: &str) -> Option<i64> {
    let mut it = date_s.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (it.next()??, it.next()??, it.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn shift(d: &str, by: i64) -> String {
    days_of(d).map(|n| date(n + by)).unwrap_or_default()
}

/// Today, in UTC.
pub fn today() -> String {
    date((wordcraft_engine::cmd::now_unix() / 86_400) as i64)
}

fn doc_key(s: &Session) -> String {
    match &s.path {
        Some(p) => p.to_string_lossy().into_owned(),
        None => format!("unsaved-{}", s.document_id()),
    }
}

fn body_words(doc: &Document) -> u64 {
    doc.final_text(StoryRef::Body).split_whitespace().count() as u64
}

fn save_writing(st: &State) {
    if let Some(p) = &st.path
        && let Ok(text) = serde_json::to_string_pretty(&st.writing)
    {
        let _ = std::fs::write(p, text);
    }
}

/// Counts the session's words for today and saves the day's totals.
pub fn track(s: &Session) {
    let key = doc_key(s);
    let words = body_words(&s.doc);
    with_state(|st| {
        st.writing.count(&key, &today(), words);
        save_writing(st);
    });
}

/// Starts story tools: daily writing as loaded, saved to `path`. Registers the `story.*`
/// commands, and counts the day's words on every save.
pub fn install(writing: Writing, path: Option<PathBuf>) {
    *STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(State { writing, path });
    fork::register(specs());
    fork::observe(observer);
}

fn observer(_: &mut Session, id: &str, _: &Value) -> Option<After> {
    if !matches!(id, "file.save" | "file.saveAs") {
        return None;
    }
    Some(Box::new(|s: &mut Session, r: &Result<Value, CmdError>| {
        if r.is_ok() {
            track(s);
        }
    }))
}

// ---------------------------------------------------------------- commands

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("story.cards", "Corkboard", "View › Writing", |s, v| {
            let level = v.get("level").and_then(Value::as_u64).unwrap_or(2).clamp(1, 9) as u8;
            Ok(json!({"cards": cards(&s.doc, level)}))
        })
        .pure()
        .params(r#"{"level"?: 1–9 (headings up to this level are cards; default 2)}"#),
        CommandSpec::new("story.setCard", "Card Note", "View › Writing", set_card)
            .params(r##"{"title": heading text, "note"?: string, "color"?: "#RRGGBB"|"", "status"?: string}"##),
        CommandSpec::new("story.moveCard", "Move Card", "View › Writing", |s, v| {
            let level = v.get("level").and_then(Value::as_u64).unwrap_or(2).clamp(1, 9) as u8;
            let index =
                v.get("index").and_then(Value::as_u64).ok_or_else(|| CmdError::Params("`index`: the card's place on the corkboard".into()))? as usize;
            let up = match v.get("direction").and_then(Value::as_str) {
                Some("up") => true,
                Some("down") => false,
                _ => return Err(CmdError::Params("`direction`: up or down".into())),
            };
            if !move_card(&mut s.doc, level, index, up) {
                return Err(CmdError::Failed("there's no card at that level to move past".into()));
            }
            s.relayout();
            Ok(json!({"cards": cards(&s.doc, level)}))
        })
        .params(r#"{"index": n (0 = first card), "direction": "up"|"down", "level"?: 1–9}"#),
        CommandSpec::new("story.entries", "Story Notes", "View › Writing", |s, _| Ok(json!({"entries": read(&s.doc).entries}))).pure(),
        CommandSpec::new("story.saveEntry", "Save Story Note", "View › Writing", save_entry).params(
            r#"{"kind": "character|place|thing|note", "name": string, "description"?: string, "tags"?: [string], "was"?: old name (renaming)}"#,
        ),
        CommandSpec::new("story.removeEntry", "Delete Story Note", "View › Writing", |s, v| {
            let name = v.get("name").and_then(Value::as_str).unwrap_or("");
            let mut data = read(&s.doc);
            let before = data.entries.len();
            data.entries.retain(|e| !e.name.eq_ignore_ascii_case(name));
            if data.entries.len() == before {
                return Err(CmdError::Params(format!("there's no note called {name}")));
            }
            write(&mut s.doc, &data);
            Ok(json!({"entries": data.entries}))
        })
        .params(r#"{"name": string}"#),
        CommandSpec::new("story.goal", "Writing Goal", "View › Writing", goal_cmd)
            .params(r#"{"targetWords"?: n|null, "deadline"?: "YYYY-MM-DD"|null, "daily"?: n (words a day, for the streak)}"#),
        CommandSpec::new("story.progress", "Writing Progress", "View › Writing", progress_cmd).pure(),
    ]
}

fn text_param(v: &Value, key: &str, max: usize) -> Result<Option<String>, CmdError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(Some(s.trim().to_string())),
        Some(_) => Err(CmdError::Params(format!("`{key}`: text of at most {max} characters"))),
    }
}

fn set_card(s: &mut Session, v: &Value) -> CmdResult {
    let title = text_param(v, "title", 500)?.filter(|t| !t.is_empty()).ok_or_else(|| CmdError::Params("`title` is required".into()))?;
    let titles: Vec<String> = cards(&s.doc, 9).into_iter().map(|c| c.title).collect();
    if !titles.contains(&title) {
        return Err(CmdError::Params(format!("there's no heading \"{title}\"")));
    }
    let mut data = read(&s.doc);
    let mut card = data.cards.iter().find(|c| c.title == title).cloned().unwrap_or(Card { title: title.clone(), ..Default::default() });
    if let Some(n) = text_param(v, "note", 4000)? {
        card.note = n;
    }
    if let Some(c) = text_param(v, "color", 7)? {
        card.color = c;
    }
    if let Some(st) = text_param(v, "status", 40)? {
        card.status = st;
    }
    data.cards.retain(|c| c.title != title);
    data.cards.push(card.clone());
    // Notes for headings that no longer exist go, and empty ones.
    data.cards.retain(|c| titles.contains(&c.title) && !(c.note.is_empty() && c.color.is_empty() && c.status.is_empty()));
    write(&mut s.doc, &data);
    Ok(json!({"card": card}))
}

fn save_entry(s: &mut Session, v: &Value) -> CmdResult {
    let name = text_param(v, "name", 200)?.filter(|n| !n.is_empty()).ok_or_else(|| CmdError::Params("`name` is required".into()))?;
    let kind = text_param(v, "kind", 40)?.filter(|k| !k.is_empty()).unwrap_or_else(|| "note".into());
    let description = text_param(v, "description", 20_000)?.unwrap_or_default();
    let tags: Vec<String> = v
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).take(30).collect())
        .unwrap_or_default();
    let was = text_param(v, "was", 200)?.unwrap_or_else(|| name.clone());
    let mut data = read(&s.doc);
    let entry = Entry { kind, name, description, tags };
    match data.entries.iter_mut().find(|e| e.name.eq_ignore_ascii_case(&was)) {
        Some(e) => *e = entry.clone(),
        None => {
            if data.entries.len() >= 2000 {
                return Err(CmdError::Failed("at most 2000 story notes".into()));
            }
            data.entries.push(entry.clone());
        }
    }
    write(&mut s.doc, &data);
    Ok(json!({"entry": entry}))
}

fn goal_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let mut data = read(&s.doc);
    match v.get("targetWords") {
        Some(Value::Null) => data.goal.target_words = None,
        Some(x) => {
            data.goal.target_words =
                Some(x.as_u64().filter(|n| *n > 0 && *n < 10_000_000).ok_or_else(|| CmdError::Params("`targetWords`: a number of words".into()))?
                    as u32)
        }
        None => {}
    }
    match v.get("deadline") {
        Some(Value::Null) => data.goal.deadline = None,
        Some(Value::String(d)) if days_of(d).is_some_and(|n| date(n) == *d) => data.goal.deadline = Some(d.clone()),
        Some(_) => return Err(CmdError::Params("`deadline`: YYYY-MM-DD".into())),
        None => {}
    }
    if let Some(daily) = v.get("daily") {
        let n = daily.as_u64().filter(|n| *n > 0 && *n < 1_000_000).ok_or_else(|| CmdError::Params("`daily`: words a day".into()))? as u32;
        with_state(|st| {
            st.writing.daily = n;
            save_writing(st);
        });
    }
    write(&mut s.doc, &data);
    progress_cmd(s, &json!({}))
}

fn progress_cmd(s: &mut Session, _: &Value) -> CmdResult {
    track(s);
    let goal = read(&s.doc).goal;
    let words = body_words(&s.doc);
    let day = today();
    let (written, daily, streak, best) = with_state(|st| {
        let (cur, best) = st.writing.streak(&day);
        (st.writing.days.get(&day).copied().unwrap_or(0), st.writing.daily, cur, best)
    })
    .unwrap_or((0, 500, 0, 0));
    let days_left = goal.deadline.as_deref().and_then(days_of).zip(days_of(&day)).map(|(d, t)| d - t);
    let per_day = match (goal.target_words, days_left) {
        (Some(t), Some(left)) if left > 0 => Some(u64::from(t).saturating_sub(words).div_ceil(left as u64)),
        _ => None,
    };
    Ok(json!({
        "words": words,
        "target": goal.target_words,
        "percent": goal.target_words.map(|t| (words as f64 / f64::from(t.max(1)) * 100.0).min(100.0).round()),
        "deadline": goal.deadline,
        "daysLeft": days_left,
        "wordsPerDayToFinish": per_day,
        "today": written,
        "daily": daily,
        "streak": streak,
        "bestStreak": best,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    static TURN: Mutex<()> = Mutex::new(());

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let g = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        install(Writing::default(), None);
        g
    }

    /// Chapter One (with Scene A, Scene B) and Chapter Two, with text under each.
    fn novel() -> Session {
        let mut s =
            Session::new(Document::from_text("Chapter One\nIt began.\nScene A\nRain fell.\nScene B\nThe sun rose.\nChapter Two\nIt ended here."));
        for (i, style) in [(0, "Heading 1"), (2, "Heading 2"), (4, "Heading 2"), (6, "Heading 1")] {
            let at = wordcraft_doc::Pos { story: StoryRef::Body, path: wordcraft_doc::Path(vec![i]), off: 0 };
            s.sel = wordcraft_engine::Selection { anchor: at.clone(), focus: at };
            s.run("para.style", &json!({"style": style})).unwrap();
        }
        s
    }

    fn titles(s: &mut Session, level: u8) -> Vec<String> {
        let v = s.run("story.cards", &json!({"level": level})).unwrap();
        v["cards"].as_array().unwrap().iter().map(|c| c["title"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn cards_move_with_their_scenes_and_keep_notes_in_the_docx() {
        let _t = fresh();
        let mut s = novel();
        assert_eq!(titles(&mut s, 2), ["Chapter One", "Scene A", "Scene B", "Chapter Two"]);
        let cards = s.run("story.cards", &json!({})).unwrap();
        assert_eq!(cards["cards"][0]["words"], 11, "a chapter counts its scenes too");
        assert_eq!(cards["cards"][1]["synopsis"], "Rain fell.");
        // Chapter Two before Chapter One, scenes and all.
        s.run("story.moveCard", &json!({"index": 3, "direction": "up"})).unwrap();
        assert_eq!(titles(&mut s, 2), ["Chapter Two", "Chapter One", "Scene A", "Scene B"]);
        assert!(s.doc.final_text(StoryRef::Body).starts_with("Chapter Two\nIt ended here.\nChapter One"));
        // A scene moves only among its chapter's scenes.
        s.run("story.moveCard", &json!({"index": 3, "direction": "up"})).unwrap();
        assert_eq!(titles(&mut s, 2), ["Chapter Two", "Chapter One", "Scene B", "Scene A"]);
        assert!(s.run("story.moveCard", &json!({"index": 2, "direction": "up"})).is_err());
        s.run("edit.undo", &json!({})).unwrap();
        assert_eq!(titles(&mut s, 2), ["Chapter Two", "Chapter One", "Scene A", "Scene B"]);

        s.run("story.setCard", &json!({"title": "Scene A", "note": "Introduce the storm. ".repeat(40), "color": "#CC3333", "status": "draft"}))
            .unwrap();
        s.run("story.saveEntry", &json!({"kind": "character", "name": "Mara", "description": "Lighthouse keeper.", "tags": ["lead"]})).unwrap();
        s.run("story.goal", &json!({"targetWords": 80000, "deadline": "2027-06-30"})).unwrap();
        assert!(s.doc.custom_props.iter().filter(|p| p.name.starts_with(PROP)).all(|p| p.value.chars().count() <= CHUNK));
        assert!(s.doc.custom_props.iter().filter(|p| p.name.starts_with(PROP)).count() > 1);

        let dir = std::env::temp_dir().join(format!("wc-story-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("novel.docx");
        s.run("file.saveAs", &json!({"path": path.to_string_lossy()})).unwrap();
        let mut back = Session::new(Document::from_text(""));
        back.run("file.open", &json!({"path": path.to_string_lossy()})).unwrap();
        let data = read(&back.doc);
        assert_eq!(data.entries[0].name, "Mara");
        assert_eq!(data.goal.target_words, Some(80000));
        let cards = back.run("story.cards", &json!({})).unwrap();
        let scene_a = cards["cards"].as_array().unwrap().iter().find(|c| c["title"] == "Scene A").unwrap().clone();
        assert_eq!(scene_a["status"], "draft");
        assert!(scene_a["note"].as_str().unwrap().starts_with("Introduce the storm."));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn daily_counts_and_streaks() {
        let mut w = Writing { daily: 100, ..Default::default() };
        w.count("a", "2026-12-01", 1000);
        w.count("a", "2026-12-01", 1150);
        w.count("a", "2026-12-01", 1100);
        assert_eq!(w.days["2026-12-01"], 150, "deleting doesn't take back a day's writing");
        w.count("a", "2026-12-02", 1100);
        w.count("b", "2026-12-02", 50);
        w.count("a", "2026-12-02", 1160);
        w.count("b", "2026-12-02", 100);
        assert_eq!(w.days["2026-12-02"], 110);
        assert_eq!(w.streak("2026-12-03"), (2, 2), "today is still short: the streak runs to yesterday");
        w.count("a", "2026-12-03", 1160);
        w.count("a", "2026-12-03", 1300);
        assert_eq!(w.streak("2026-12-03"), (3, 3));
        assert_eq!(date(days_of("2024-02-29").unwrap() + 1), "2024-03-01");
        assert_eq!(shift("2026-01-01", -1), "2025-12-31");
    }

    #[test]
    fn progress_and_goal_checks() {
        let _t = fresh();
        let mut s = novel();
        assert!(s.run("story.goal", &json!({"deadline": "2027-02-30"})).is_err());
        let p = s.run("story.goal", &json!({"targetWords": 100, "daily": 5})).unwrap();
        assert_eq!(p["words"], 18);
        assert_eq!(p["percent"], 18.0);
        assert_eq!(p["daily"], 5);
        s.run("story.saveEntry", &json!({"name": "Old pier", "kind": "place"})).unwrap();
        s.run("story.saveEntry", &json!({"name": "The pier", "kind": "place", "was": "Old pier"})).unwrap();
        assert_eq!(read(&s.doc).entries.len(), 1);
        s.run("story.removeEntry", &json!({"name": "the pier"})).unwrap();
        assert!(read(&s.doc).entries.is_empty());
    }
}
