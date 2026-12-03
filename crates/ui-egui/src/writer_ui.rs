//! The Writer pane (private build): version history, corkboard, story notes and writing goals.
//! View › Writing opens it (`ui.writer`). Its state lives here, like the Brand pane's; every
//! action is a `history.*` or `story.*` command.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::layout_components::Row;
use craft::ui::notices::Notice;
use craft::ui::pickers::Select;
use craft::ui::sections::Section;
use craft::ui::text::TextField;
use egui::Ui;
use serde_json::{Value, json};

use crate::WordApp;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Part {
    #[default]
    History,
    Corkboard,
    Notes,
    Goals,
}

#[derive(Default)]
struct EntryForm {
    kind: String,
    name: String,
    description: String,
    tags: String,
    /// The name it had when editing began (renaming).
    was: Option<String>,
}

#[derive(Default)]
struct State {
    open: bool,
    part: Part,
    status: Option<(bool, String)>,
    label: String,
    /// The comparison shown: the snapshot id and its rows.
    compare: Option<(String, Vec<Value>)>,
    only_changes: bool,
    level: u8,
    /// The card being edited: title, note, status, colour.
    card: Option<(String, String, String, String)>,
    entry: EntryForm,
    filter: String,
    target: String,
    deadline: String,
    daily: String,
    progress: Option<(Instant, Value)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|c| f(c.borrow_mut().get_or_insert_with(|| State { only_changes: true, level: 2, ..Default::default() })))
}

/// Version history and story tools: commands and saved settings, once per process.
pub fn install() {
    if let Some(root) = wordcraft_history::default_root() {
        wordcraft_history::install(root, wordcraft_history::CAP_BYTES);
    }
    wordcraft_story::install(wordcraft_story::Writing::load(), wordcraft_story::Writing::file());
}

pub fn is_open() -> bool {
    with(|st| st.open)
}

pub fn set_open(open: bool) {
    with(|st| st.open = open);
}

/// `ui.writer`: opens or closes the pane, or shows a part (`section`: history, corkboard,
/// notes, goals).
pub fn command(_app: &mut WordApp, p: &Value) -> Result<Value, String> {
    with(|st| {
        if let Some(section) = p.get("section").and_then(Value::as_str) {
            st.part = match section {
                "history" => Part::History,
                "corkboard" => Part::Corkboard,
                "notes" => Part::Notes,
                "goals" => Part::Goals,
                other => return Err(format!("`section` must be history, corkboard, notes or goals, not {other:?}")),
            };
            st.open = true;
        }
        match p.get("value") {
            Some(Value::Bool(v)) => st.open = *v,
            Some(_) => return Err("`value` must be true or false".into()),
            None if p.get("section").is_none() => st.open = !st.open,
            None => {}
        }
        Ok(json!({"open": st.open}))
    })
}

fn report(r: Result<Value, String>, ok: &str) {
    with(|st| {
        st.status = Some(match r {
            Ok(_) => (false, ok.to_owned()),
            Err(e) => (true, e),
        })
    });
}

/// A snapshot's time, in the computer's time zone (UTC on the web).
fn when(unix: i64) -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use chrono::TimeZone;
        if let Some(t) = chrono::Local.timestamp_opt(unix, 0).single() {
            return t.format("%Y-%m-%d %H:%M").to_string();
        }
    }
    let secs = unix.rem_euclid(86_400);
    format!("{} {:02}:{:02} UTC", wordcraft_story::date(unix.div_euclid(86_400)), secs / 3600, secs % 3600 / 60)
}

/// What the pane shows of the document itself (corkboard titles and first words, notes), for
/// the translation audit: document content, not interface text.
pub fn document_texts(s: &wordcraft_engine::Session) -> Vec<String> {
    let mut out = Vec::new();
    for c in wordcraft_story::cards(&s.doc, 9) {
        out.push(c.title.clone());
        if !c.synopsis.is_empty() {
            out.push(format!("{}…", c.synopsis));
        }
        out.push(c.note);
    }
    for e in wordcraft_story::read(&s.doc).entries {
        out.push(e.description.clone());
        out.push(e.name);
    }
    out
}

/// The pane's body.
pub fn pane(app: &mut WordApp, ui: &mut Ui) {
    let part = with(|st| st.part);
    Row::new().wrap(true).show(ui, |ui, _| {
        for (p, label) in [(Part::History, "History"), (Part::Corkboard, "Corkboard"), (Part::Notes, "Notes"), (Part::Goals, "Goals")] {
            let label = if part == p { format!("• {}", tl!(label)) } else { tl!(label).to_owned() };
            if Button::new(label).show(ui).clicked() {
                with(|st| st.part = p);
            }
        }
    });
    match part {
        Part::History => history(app, ui),
        Part::Corkboard => corkboard(app, ui),
        Part::Notes => notes(app, ui),
        Part::Goals => goals(app, ui),
    }
    if let Some((error, text)) = with(|st| st.status.clone()) {
        Notice::new(if error { Tone::Bad } else { Tone::Good }, text).show(ui);
    }
}

// ---------------------------------------------------------------- history

fn history(app: &mut WordApp, ui: &mut Ui) {
    let list = app.run("history.list", json!({})).unwrap_or(Value::Null);
    if list["saved"] != json!(true) {
        Text::new(tl!("Save the document to start its history: every save keeps a version you can compare with or go back to.").to_owned()).show(ui);
        return;
    }
    if let Some((id, rows)) = with(|st| st.compare.clone()) {
        return compare_view(app, ui, &id, &rows);
    }
    Text::new(
        tl!("Every save keeps a version. Keep one by hand with a label, compare any version with the document now, or go back to it (the current version is kept first).")
            .to_owned(),
    )
    .show(ui);
    let mut label = with(|st| std::mem::take(&mut st.label));
    TextField::new(tl!("Label"), Bind::bound(&mut label)).placeholder(tl!("e.g. Sent to editor").to_owned()).show(ui);
    if Button::new(tl!("Keep this version").to_owned()).show(ui).clicked() {
        let l = if label.trim().is_empty() { tl!("Kept by hand").to_owned() } else { label.trim().to_owned() };
        let r = app.run("history.snapshot", json!({"label": l}));
        report(r, tl!("Version kept."));
        label.clear();
    }
    with(|st| st.label = label);
    let snaps = list["snapshots"].as_array().cloned().unwrap_or_default();
    if snaps.is_empty() {
        Text::new(tl!("No versions yet.").to_owned()).show(ui);
    }
    let mut action: Option<(&str, String)> = None;
    for s in &snaps {
        let id = s["id"].as_str().unwrap_or("").to_string();
        let label = s["label"].as_str().filter(|l| !l.is_empty()).map(str::to_string).unwrap_or_else(|| tl!("Saved").to_owned());
        let line = crate::i18n::fmt(
            tl!("{when}: {label}, {words} words"),
            &[("when", &when(s["time"].as_i64().unwrap_or(0))), ("label", &label), ("words", &s["words"].to_string())],
        );
        Section::fixed(line).show(ui, |ui, _| {
            Row::new().wrap(true).show(ui, |ui, _| {
                if Button::new(tl!("Compare with now").to_owned()).show(ui).clicked() {
                    action = Some(("compare", id.clone()));
                }
                if Button::new(tl!("Restore").to_owned()).show(ui).clicked() {
                    action = Some(("restore", id.clone()));
                }
                if Button::new(tl!("Delete").to_owned()).show(ui).clicked() {
                    action = Some(("delete", id.clone()));
                }
            });
        });
    }
    match action {
        Some(("compare", id)) => match app.run("history.compare", json!({"id": id})) {
            Ok(v) => with(|st| st.compare = Some((id, v["rows"].as_array().cloned().unwrap_or_default()))),
            Err(e) => report(Err(e), ""),
        },
        Some(("restore", id)) => report(
            app.run("history.restore", json!({"id": id})),
            tl!("Version restored. Undo takes it back; the version you had is kept in the list."),
        ),
        Some((_, id)) => report(app.run("history.delete", json!({"id": id})), tl!("Version deleted.")),
        None => {}
    }
    if let Ok(u) = app.run("history.usage", json!({})) {
        let mb = |b: &Value| format!("{:.0}", b.as_f64().unwrap_or(0.0) / 1_048_576.0);
        Text::new(crate::i18n::fmt(
            tl!("History uses {used} MB of {cap} MB; the oldest versions go first."),
            &[("used", &mb(&u["bytes"])), ("cap", &mb(&u["cap"]))],
        ))
        .show(ui);
    }
}

fn compare_view(app: &mut WordApp, ui: &mut Ui, id: &str, rows: &[Value]) {
    let changed = rows.iter().filter(|r| r["kind"] != "same").count();
    Text::new(crate::i18n::fmt(tl!("{count} paragraphs differ. Left: that version. Right: the document now."), &[("count", &changed.to_string())]))
        .show(ui);
    let only = with(|st| st.only_changes);
    let mut back = false;
    let mut restore = false;
    Row::new().wrap(true).show(ui, |ui, _| {
        back = Button::new(tl!("Back to the list").to_owned()).show(ui).clicked();
        let label = if only { tl!("Show everything") } else { tl!("Show only changes") };
        if Button::new(label.to_owned()).show(ui).clicked() {
            with(|st| st.only_changes = !only);
        }
        restore = Button::new(tl!("Restore that version").to_owned()).show(ui).clicked();
    });
    let visuals = ui.visuals().clone();
    let tint = |kind: &str| match kind {
        "added" => Some(egui::Color32::from_rgba_unmultiplied(0x2E, 0xA0, 0x43, 60)),
        "removed" => Some(egui::Color32::from_rgba_unmultiplied(0xD0, 0x3A, 0x3A, 60)),
        "changed" => Some(egui::Color32::from_rgba_unmultiplied(0xE0, 0xA0, 0x20, 60)),
        _ => None,
    };
    egui::ScrollArea::vertical().max_height(480.0).show(ui, |ui| {
        for r in rows.iter().filter(|r| !only || r["kind"] != "same").take(1000) {
            let kind = r["kind"].as_str().unwrap_or("same");
            ui.columns(2, |cols| {
                for (col, side) in cols.iter_mut().zip(["left", "right"]) {
                    let text = r[side].as_str().unwrap_or("");
                    let fill = tint(kind).filter(|_| !text.is_empty()).unwrap_or(visuals.panel_fill);
                    egui::Frame::new().inner_margin(4.0).fill(fill).show(col, |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(text).color(visuals.text_color())).wrap());
                    });
                }
            });
        }
    });
    if back {
        with(|st| st.compare = None);
    }
    if restore {
        let r = app.run("history.restore", json!({"id": id}));
        with(|st| st.compare = None);
        report(r, tl!("Version restored. Undo takes it back; the version you had is kept in the list."));
    }
}

// ---------------------------------------------------------------- corkboard

const STATUSES: [&str; 5] = ["", "idea", "draft", "revised", "done"];
const COLOURS: [(&str, &str); 6] =
    [("", "None"), ("#D64545", "Red"), ("#E0A020", "Amber"), ("#2EA043", "Green"), ("#3B7DD8", "Blue"), ("#8A4FD8", "Purple")];

fn colour(hex: &str) -> Option<egui::Color32> {
    let h = hex.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6)?;
    Some(egui::Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn corkboard(app: &mut WordApp, ui: &mut Ui) {
    Text::new(tl!("Each heading is a card. Move a card and its whole chapter or scene moves with it.").to_owned()).show(ui);
    let level = with(|st| st.level);
    let levels: Vec<Entry<String>> =
        (1..=3).map(|n| Entry::new(n.to_string(), crate::i18n::fmt(tl!("Headings 1 to {n}"), &[("n", &n.to_string())]))).collect();
    if let Some(l) = Select::new(tl!("Cards:"), Bind::given(level.to_string()), &levels).show(ui).value().cloned() {
        with(|st| st.level = l.parse().unwrap_or(2));
    }
    let cards = app.run("story.cards", json!({"level": level})).ok().and_then(|v| v["cards"].as_array().cloned()).unwrap_or_default();
    if cards.is_empty() {
        Text::new(tl!("No headings yet: give chapters and scenes a Heading style (Home › Styles) to see them here.").to_owned()).show(ui);
        return;
    }
    let mut action: Option<(&str, Value, &str)> = None;
    let editing = with(|st| st.card.as_ref().map(|c| c.0.clone()));
    for (i, c) in cards.iter().enumerate() {
        let title = c["title"].as_str().unwrap_or("").to_string();
        let indent = (c["level"].as_u64().unwrap_or(1).saturating_sub(1) * 14).min(60) as i8;
        let fill = colour(c["color"].as_str().unwrap_or("")).map(|k| k.gamma_multiply(0.25)).unwrap_or(ui.visuals().faint_bg_color);
        egui::Frame::group(ui.style()).fill(fill).inner_margin(6.0).outer_margin(egui::Margin { left: indent, ..Default::default() }).show(
            ui,
            |ui| {
                ui.set_width(ui.available_width());
                ui.strong(title.clone());
                let status = c["status"].as_str().unwrap_or("");
                let meta = if status.is_empty() {
                    crate::i18n::fmt(tl!("{words} words"), &[("words", &c["words"].to_string())])
                } else {
                    crate::i18n::fmt(tl!("{words} words, {status}"), &[("words", &c["words"].to_string()), ("status", tl!(status))])
                };
                Text::new(meta).show(ui);
                let syn = c["synopsis"].as_str().unwrap_or("");
                if !syn.is_empty() {
                    Text::new(format!("{syn}…")).show(ui);
                }
                let note = c["note"].as_str().unwrap_or("");
                if !note.is_empty() {
                    Text::new(crate::i18n::fmt(tl!("Note: {note}"), &[("note", note)])).show(ui);
                }
                Row::new().wrap(true).show(ui, |ui, _| {
                    if Button::new(tl!("Go to").to_owned()).show(ui).clicked() {
                        let at = json!({"block": c["start"], "off": 0});
                        action = Some(("select.range", json!({"anchor": at, "focus": at}), ""));
                    }
                    if Button::new(tl!("Move up").to_owned()).show(ui).clicked() {
                        action = Some(("story.moveCard", json!({"index": i, "direction": "up", "level": level}), tl!("Card moved.")));
                    }
                    if Button::new(tl!("Move down").to_owned()).show(ui).clicked() {
                        action = Some(("story.moveCard", json!({"index": i, "direction": "down", "level": level}), tl!("Card moved.")));
                    }
                    if Button::new(tl!("Edit card").to_owned()).show(ui).clicked() {
                        with(|st| {
                            st.card = Some((title.clone(), note.to_string(), status.to_string(), c["color"].as_str().unwrap_or("").to_string()))
                        });
                    }
                });
                if editing.as_deref() == Some(title.as_str()) {
                    card_form(app, ui);
                }
            },
        );
    }
    if let Some((id, v, ok)) = action {
        let r = app.run(id, v);
        if ok.is_empty() {
            with(|st| st.status = r.err().map(|e| (true, e)));
        } else {
            report(r, ok);
        }
    }
}

fn card_form(app: &mut WordApp, ui: &mut Ui) {
    let Some(mut card) = with(|st| st.card.take()) else { return };
    TextField::new(tl!("Note"), Bind::bound(&mut card.1)).lines(2).max_lines(6).show(ui);
    let statuses: Vec<Entry<String>> =
        STATUSES.iter().map(|s| Entry::new((*s).to_string(), if s.is_empty() { tl!("No status").to_owned() } else { tl!(s).to_owned() })).collect();
    if let Some(s) = Select::new(tl!("Status:"), Bind::given(card.2.clone()), &statuses).show(ui).value().cloned() {
        card.2 = s;
    }
    let colours: Vec<Entry<String>> = COLOURS.iter().map(|(hex, name)| Entry::new((*hex).to_string(), tl!(name).to_owned())).collect();
    if let Some(c) = Select::new(tl!("Colour:"), Bind::given(card.3.clone()), &colours).show(ui).value().cloned() {
        card.3 = c;
    }
    let mut save = false;
    let mut cancel = false;
    Row::new().show(ui, |ui, _| {
        save = Button::new(tl!("Save card").to_owned()).show(ui).clicked();
        cancel = Button::new(tl!("Cancel").to_owned()).show(ui).clicked();
    });
    if save {
        let r = app.run("story.setCard", json!({"title": card.0, "note": card.1, "status": card.2, "color": card.3}));
        report(r, tl!("Card saved in the document."));
    } else if !cancel {
        with(|st| st.card = Some(card));
    }
}

// ---------------------------------------------------------------- notes

const KINDS: [&str; 4] = ["character", "place", "thing", "note"];

fn notes(app: &mut WordApp, ui: &mut Ui) {
    Text::new(tl!("Characters, places and things in your story. They're saved in the document and travel with it.").to_owned()).show(ui);
    let entries = app.run("story.entries", json!({})).ok().and_then(|v| v["entries"].as_array().cloned()).unwrap_or_default();
    let filter = with(|st| st.filter.clone());
    let mut kinds: Vec<Entry<String>> = vec![Entry::new(String::new(), tl!("Everything").to_owned())];
    kinds.extend(KINDS.iter().map(|k| Entry::new((*k).to_string(), tl!(k).to_owned())));
    if let Some(f) = Select::new(tl!("Show:"), Bind::given(filter.clone()), &kinds).show(ui).value().cloned() {
        with(|st| st.filter = f);
    }
    let mut action: Option<Value> = None;
    for e in entries.iter().filter(|e| filter.is_empty() || e["kind"] == filter.as_str()) {
        let name = e["name"].as_str().unwrap_or("").to_string();
        let kind = e["kind"].as_str().unwrap_or("note");
        Section::fixed(format!("{name} ({})", tl!(kind))).show(ui, |ui, _| {
            let d = e["description"].as_str().unwrap_or("");
            if !d.is_empty() {
                Text::new(d.to_string()).show(ui);
            }
            let tags: Vec<&str> = e["tags"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            if !tags.is_empty() {
                Text::new(crate::i18n::fmt(tl!("Tags: {tags}"), &[("tags", &tags.join(", "))])).show(ui);
            }
            Row::new().wrap(true).show(ui, |ui, _| {
                if Button::new(tl!("Edit").to_owned()).show(ui).clicked() {
                    with(|st| {
                        st.entry = EntryForm {
                            kind: kind.to_string(),
                            name: name.clone(),
                            description: d.to_string(),
                            tags: tags.join(", "),
                            was: Some(name.clone()),
                        }
                    });
                }
                if Button::new(tl!("Delete").to_owned()).show(ui).clicked() {
                    action = Some(json!({"name": name}));
                }
            });
        });
    }
    if let Some(v) = action {
        report(app.run("story.removeEntry", v), tl!("Note deleted."));
    }
    let editing = with(|st| st.entry.was.is_some());
    let title = if editing { tl!("Edit note") } else { tl!("New note") };
    Section::fixed(title.to_owned()).show(ui, |ui, _| entry_form(app, ui));
}

fn entry_form(app: &mut WordApp, ui: &mut Ui) {
    let mut f = with(|st| std::mem::take(&mut st.entry));
    if f.kind.is_empty() {
        f.kind = "character".into();
    }
    let kinds: Vec<Entry<String>> = KINDS.iter().map(|k| Entry::new((*k).to_string(), tl!(k).to_owned())).collect();
    if let Some(k) = Select::new(tl!("Kind:"), Bind::given(f.kind.clone()), &kinds).show(ui).value().cloned() {
        f.kind = k;
    }
    TextField::new(tl!("Name"), Bind::bound(&mut f.name)).show(ui);
    TextField::new(tl!("Description"), Bind::bound(&mut f.description)).lines(3).max_lines(10).show(ui);
    TextField::new(tl!("Tags"), Bind::bound(&mut f.tags)).placeholder(tl!("Comma-separated, e.g. lead, Act 1").to_owned()).show(ui);
    let mut save = false;
    let mut clear = false;
    Row::new().show(ui, |ui, _| {
        save = Button::new(tl!("Save note").to_owned()).enabled(!f.name.trim().is_empty()).show(ui).clicked();
        clear = f.was.is_some() && Button::new(tl!("New note").to_owned()).show(ui).clicked();
    });
    if save {
        let tags: Vec<&str> = f.tags.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
        let mut v = json!({"kind": f.kind, "name": f.name.trim(), "description": f.description, "tags": tags});
        if let Some(was) = &f.was {
            v["was"] = json!(was);
        }
        let r = app.run("story.saveEntry", v);
        let ok = r.is_ok();
        report(r, tl!("Note saved in the document."));
        if ok {
            f = EntryForm::default();
        }
    }
    if clear {
        f = EntryForm::default();
    }
    with(|st| st.entry = f);
}

// ---------------------------------------------------------------- goals

fn goals(app: &mut WordApp, ui: &mut Ui) {
    // Counted again every few seconds while shown (and on every save).
    let stale = with(|st| st.progress.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(5)));
    if stale && let Ok(p) = app.run("story.progress", json!({})) {
        with(|st| {
            if st.progress.is_none() {
                st.target = p["target"].as_u64().map(|n| n.to_string()).unwrap_or_default();
                st.deadline = p["deadline"].as_str().unwrap_or("").to_string();
                st.daily = p["daily"].to_string();
            }
            st.progress = Some((Instant::now(), p));
        });
    }
    ui.ctx().request_repaint_after(Duration::from_secs(5));
    let Some(p) = with(|st| st.progress.as_ref().map(|(_, p)| p.clone())) else { return };
    let words = p["words"].as_u64().unwrap_or(0).to_string();
    match p["target"].as_u64() {
        Some(t) => {
            Text::new(crate::i18n::fmt(tl!("{words} of {target} words"), &[("words", &words), ("target", &t.to_string())])).show(ui);
            ui.add(egui::ProgressBar::new((p["percent"].as_f64().unwrap_or(0.0) / 100.0) as f32).show_percentage());
        }
        None => {
            Text::new(crate::i18n::fmt(tl!("{words} words"), &[("words", &words)])).show(ui);
        }
    }
    if let (Some(left), Some(deadline)) = (p["daysLeft"].as_i64(), p["deadline"].as_str()) {
        let line = match p["wordsPerDayToFinish"].as_u64() {
            Some(per) if left > 0 => crate::i18n::fmt(
                tl!("{days} days to {deadline}: about {per} words a day to finish."),
                &[("days", &left.to_string()), ("deadline", deadline), ("per", &per.to_string())],
            ),
            _ if left < 0 => crate::i18n::fmt(tl!("The deadline, {deadline}, has passed."), &[("deadline", deadline)]),
            _ => crate::i18n::fmt(tl!("The deadline is today, {deadline}."), &[("deadline", deadline)]),
        };
        Text::new(line).show(ui);
    }
    let today = p["today"].as_u64().unwrap_or(0);
    let daily = p["daily"].as_u64().unwrap_or(500).max(1);
    Text::new(crate::i18n::fmt(tl!("Today: {today} of {daily} words"), &[("today", &today.to_string()), ("daily", &daily.to_string())])).show(ui);
    ui.add(egui::ProgressBar::new((today as f32 / daily as f32).min(1.0)));
    Text::new(crate::i18n::fmt(
        tl!("Streak: {streak} days (best {best})"),
        &[("streak", &p["streak"].to_string()), ("best", &p["bestStreak"].to_string())],
    ))
    .show(ui);
    Section::fixed(tl!("Set goals").to_owned()).show(ui, |ui, _| {
        let (mut target, mut deadline, mut daily) =
            with(|st| (std::mem::take(&mut st.target), std::mem::take(&mut st.deadline), std::mem::take(&mut st.daily)));
        TextField::new(tl!("Words for this document"), Bind::bound(&mut target)).placeholder(tl!("e.g. 80000").to_owned()).show(ui);
        TextField::new(tl!("Deadline"), Bind::bound(&mut deadline)).placeholder(tl!("YYYY-MM-DD").to_owned()).show(ui);
        TextField::new(tl!("Words a day"), Bind::bound(&mut daily)).show(ui);
        if Button::new(tl!("Save goals").to_owned()).show(ui).clicked() {
            let num = |s: &str| s.trim().parse::<u64>().ok();
            let mut v = json!({
                "targetWords": num(&target).map_or(Value::Null, |n| json!(n)),
                "deadline": if deadline.trim().is_empty() { Value::Null } else { json!(deadline.trim()) },
            });
            if let Some(d) = num(&daily) {
                v["daily"] = json!(d);
            }
            let r = app.run("story.goal", v);
            with(|st| st.progress = None);
            report(r, tl!("Goals saved. This document's goal travels with it; the daily goal is yours."));
        }
        with(|st| (st.target, st.deadline, st.daily) = (target, deadline, daily));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pane_opens_by_section_and_its_commands_are_registered() {
        crate::ai_ui::install();
        let mut app = WordApp::new(wordcraft_engine::Session::new(wordcraft_doc::Document::from_text("Text")), crate::Services::default());
        app.run("ui.writer", json!({"section": "corkboard"})).unwrap();
        assert!(is_open());
        for id in ["history.list", "history.restore", "story.cards", "story.goal"] {
            assert!(app.session.registry.get(id).is_some(), "{id}");
        }
        assert!(app.run("ui.writer", json!({"section": "timeline"})).is_err());
        app.run("ui.writer", json!({"value": false})).unwrap();
        assert!(!is_open());
        assert!(colour("#3B7DD8").is_some() && colour("blue").is_none());
    }
}
