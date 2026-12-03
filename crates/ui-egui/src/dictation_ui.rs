//! Dictation in the window (private build, desktop only).
//!
//! Hold F5 while WordCraft is focused (fn+F5 on a Mac laptop) and speak; let go and Whisper
//! writes what you said at the cursor, on this computer. Home › Dictate (`tools.dictate`) does
//! the same with two clicks: start, then stop. While it listens a small badge at the bottom of
//! the window shows the microphone level.
//!
//! Your words are inserted as your own typing. With "AI clean-up" on, the dictation provider then
//! tidies what you said (punctuation, capitals, filler words, mis-heard words) as tracked
//! changes under its name, through the AI pane's pipeline, so you accept or reject them.
//!
//! The speech model is downloaded once, only when you click Download (whisper.cpp's file on
//! Hugging Face, checked against its published SHA-1). Audio stays in memory and is dropped
//! after transcription; nothing is logged.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::layout_components::Row;
use craft::ui::pickers::Select;
use craft::ui::sections::Section;
use egui::Ui;
use serde_json::json;
use wordcraft_dictation::{Model, Recorder, Settings, Transcriber, joined_to};
use wordcraft_engine::CommandSpec;

use crate::WordApp;

/// Set by `tools.dictate` (the Dictate button): start or stop on the next frame.
static TOGGLE: AtomicBool = AtomicBool::new(false);

/// How long a message stays in the badge.
const MESSAGE_FOR: Duration = Duration::from_secs(6);

enum Phase {
    Idle,
    Recording { recorder: Recorder, held: bool, since: Instant },
    Transcribing { rx: Receiver<Result<String, String>>, document: u64 },
}

enum Progress {
    Bytes(u64, u64),
    Done(Result<(), String>),
}

struct Download {
    model: Model,
    rx: Receiver<Progress>,
    cancel: Arc<AtomicBool>,
    got: u64,
    total: u64,
}

/// A loaded model, kept for the next dictation.
type Loaded = Arc<Mutex<Option<(Model, Arc<Transcriber>)>>>;

struct State {
    phase: Phase,
    settings: Settings,
    loaded: Loaded,
    download: Option<Download>,
    /// (is an error, text, since).
    message: Option<(bool, String, Instant)>,
    /// The badge offers the model download.
    wants_model: bool,
}

impl Default for State {
    fn default() -> Self {
        State { phase: Phase::Idle, settings: Settings::load(), loaded: Arc::default(), download: None, message: None, wants_model: false }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs `f` on the state (made on first use). Not re-entrant: `f` must not call back in here.
fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|cell| f(cell.borrow_mut().get_or_insert_with(State::default)))
}

/// Registers `tools.dictate` (the Home › Dictate button) for sessions made after this call.
pub fn install() {
    wordcraft_engine::cmd::fork::register(vec![
        CommandSpec::new("tools.dictate", "Dictate", "Home › Voice", |_, _| {
            TOGGLE.store(true, Ordering::Relaxed);
            Ok(json!({"toggled": true}))
        })
        .pure(),
    ]);
}

fn say(st: &mut State, error: bool, text: impl Into<String>) {
    st.message = Some((error, text.into(), Instant::now()));
}

/// The text before the cursor in its paragraph (at most 300 characters), objects left out.
fn before_cursor(app: &WordApp) -> String {
    let focus = &app.session.sel.focus;
    let Some(p) = app.session.doc.para_at(focus) else { return String::new() };
    let text = p.text.get(..focus.off.min(p.text.len())).unwrap_or("").replace('\u{FFFC}', "");
    let skip = text.chars().count().saturating_sub(300);
    text.chars().skip(skip).collect()
}

/// Once per frame: the dictation key and button, finished downloads and transcriptions, and the
/// badge.
pub fn tick(app: &mut WordApp, ctx: &egui::Context) {
    let (down, up) = ctx.input(|i| {
        let mut down = false;
        let mut up = false;
        for e in &i.events {
            if let egui::Event::Key { key: egui::Key::F5, pressed, repeat, modifiers, .. } = e
                && !modifiers.command
                && !modifiers.alt
            {
                if *pressed && !*repeat {
                    down = true;
                } else if !*pressed {
                    up = true;
                }
            }
        }
        (down, up)
    });
    let toggle = TOGGLE.swap(false, Ordering::Relaxed);
    let recording = with(|st| matches!(st.phase, Phase::Recording { .. }));
    let held = with(|st| matches!(st.phase, Phase::Recording { held: true, .. }));
    if (down || toggle) && !recording {
        begin(app, down && !toggle);
    } else if (toggle && recording) || (up && held) {
        finish(app);
    }
    poll_download();
    poll_transcription(app, ctx);
    badge(ctx);
}

fn begin(app: &mut WordApp, held: bool) {
    let busy = with(|st| matches!(st.phase, Phase::Transcribing { .. }));
    if busy || !app.has_document() {
        return;
    }
    with(|st| {
        let model = st.settings.model;
        if model.installed().is_none() {
            st.wants_model = true;
            return;
        }
        // Tests click every button: they never open the microphone.
        if cfg!(test) {
            return;
        }
        match Recorder::start() {
            Ok(recorder) => {
                st.message = None;
                st.phase = Phase::Recording { recorder, held, since: Instant::now() };
            }
            Err(e) => say(st, true, format!("{}: {e}", tl!("Dictation couldn't start"))),
        }
    });
}

fn finish(app: &mut WordApp) {
    let prompt = before_cursor(app);
    let document = app.session.document_id();
    with(|st| {
        let Phase::Recording { recorder, since, .. } = std::mem::replace(&mut st.phase, Phase::Idle) else { return };
        let audio = recorder.stop();
        if since.elapsed() < Duration::from_millis(300) {
            say(st, false, tl!("Hold F5 while you speak, then let go."));
            return;
        }
        let model = st.settings.model;
        let loaded = st.loaded.clone();
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new().name("wordcraft-dictation".into()).spawn(move || {
            let result = (|| {
                let transcriber = {
                    let mut slot = loaded.lock().map_err(|_| "the speech model is unavailable".to_string())?;
                    match slot.as_ref() {
                        Some((m, t)) if *m == model => t.clone(),
                        _ => {
                            let path = model.installed().ok_or_else(|| wordcraft_dictation::DictationError::NoModel(model).to_string())?;
                            let t = Arc::new(Transcriber::load(&path).map_err(|e| e.to_string())?);
                            *slot = Some((model, t.clone()));
                            t
                        }
                    }
                };
                transcriber.transcribe(&audio, Some(&prompt)).map_err(|e| e.to_string())
            })();
            let _ = tx.send(result);
        });
        match spawned {
            Ok(_) => st.phase = Phase::Transcribing { rx, document },
            Err(e) => say(st, true, e.to_string()),
        }
    });
}

fn poll_transcription(app: &mut WordApp, ctx: &egui::Context) {
    let done = with(|st| {
        let Phase::Transcribing { rx, document } = &st.phase else { return None };
        match rx.try_recv() {
            Ok(r) => {
                let doc = *document;
                st.phase = Phase::Idle;
                Some((r, doc, st.settings.cleanup))
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let doc = *document;
                st.phase = Phase::Idle;
                Some((Err(tl!("Dictation stopped unexpectedly.").to_owned()), doc, false))
            }
        }
    });
    let Some((result, document, cleanup)) = done else { return };
    let text = match result {
        Ok(t) => t,
        Err(e) => return with(|st| say(st, true, e)),
    };
    if text.trim().is_empty() {
        return with(|st| say(st, false, tl!("Nothing was heard. Check the microphone and try again.")));
    }
    if document != app.session.document_id() {
        return with(|st| say(st, true, tl!("The document changed while you spoke, so nothing was inserted.")));
    }
    let insert = joined_to(&before_cursor(app), &text);
    if let Err(e) = app.run("text.insert", json!({"text": insert})) {
        return with(|st| say(st, true, e));
    }
    if cleanup && let Err(why) = crate::ai_ui::start_cleanup(app, ctx, text) {
        with(|st| say(st, true, format!("{} {why}", tl!("AI clean-up didn't run:"))));
    }
}

fn start_download(st: &mut State, model: Model, ctx: &egui::Context) {
    if st.download.is_some() {
        return;
    }
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let repaint = ctx.clone();
    let spawned = std::thread::Builder::new().name("wordcraft-model-download".into()).spawn(move || {
        let mut last = Instant::now();
        let progress_tx = tx.clone();
        let result = model.download(
            &mut |got, total| {
                if last.elapsed() > Duration::from_millis(150) {
                    last = Instant::now();
                    let _ = progress_tx.send(Progress::Bytes(got, total));
                    repaint.request_repaint();
                }
            },
            &stop,
        );
        let _ = tx.send(Progress::Done(result.map(|_| ()).map_err(|e| e.to_string())));
        repaint.request_repaint();
    });
    match spawned {
        Ok(_) => {
            st.download = Some(Download { model, rx, cancel, got: 0, total: u64::from(model.megabytes()) * 1_048_576 });
            st.wants_model = false;
        }
        Err(e) => say(st, true, e.to_string()),
    }
}

fn poll_download() {
    with(|st| {
        let Some(d) = st.download.as_mut() else { return };
        let mut finished = None;
        while let Ok(msg) = d.rx.try_recv() {
            match msg {
                Progress::Bytes(got, total) => (d.got, d.total) = (got, total),
                Progress::Done(r) => finished = Some(r),
            }
        }
        if let Some(r) = finished {
            st.download = None;
            match r {
                Ok(()) => say(st, false, tl!("Speech model ready. Hold F5 and speak.")),
                Err(e) => say(st, true, e),
            }
        }
    });
}

/// The badge at the bottom of the window while dictation has something to say.
fn badge(ctx: &egui::Context) {
    let show = with(|st| {
        if st.message.as_ref().is_some_and(|(_, _, at)| at.elapsed() > MESSAGE_FOR) {
            st.message = None;
        }
        !matches!(st.phase, Phase::Idle) || st.download.is_some() || st.message.is_some() || st.wants_model
    });
    if !show {
        return;
    }
    ctx.request_repaint_after(Duration::from_millis(100));
    egui::Area::new(egui::Id::unique("wordcraft-dictation-badge"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -56.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(420.0);
                badge_body(ui, ctx);
            });
        });
}

fn badge_body(ui: &mut Ui, ctx: &egui::Context) {
    with(|st| {
        if let Some(d) = &st.download {
            let share = if d.total > 0 { d.got as f32 / d.total as f32 } else { 0.0 };
            Text::new(crate::i18n::fmt(tl!("Downloading the {model} speech model…"), &[("model", tl!(d.model.label()))])).show(ui);
            ui.add(egui::ProgressBar::new(share).show_percentage());
            if Button::new(tl!("Cancel").to_owned()).show(ui).clicked() {
                d.cancel.store(true, Ordering::Relaxed);
            }
            return;
        }
        match &st.phase {
            Phase::Recording { recorder, held, .. } => {
                let how = if *held { tl!("Listening… let go of F5 to insert.") } else { tl!("Listening… click Dictate again to insert.") };
                Text::new(how.to_owned()).show(ui);
                ui.add(egui::ProgressBar::new((recorder.level() * 3.0).min(1.0)).desired_width(240.0));
                return;
            }
            Phase::Transcribing { .. } => {
                Text::new(tl!("Writing down what you said…").to_owned()).show(ui);
                return;
            }
            Phase::Idle => {}
        }
        if st.wants_model {
            let model = st.settings.model;
            Text::new(crate::i18n::fmt(
                tl!("Dictation needs a speech model ({size} MB), downloaded once from the whisper.cpp project on Hugging Face. It runs on this computer: nothing you say is sent anywhere."),
                &[("size", &model.megabytes().to_string())],
            ))
            .show(ui);
            let mut download = false;
            let mut later = false;
            Row::new().show(ui, |ui, _| {
                download = Button::new(tl!("Download").to_owned()).show(ui).clicked();
                later = Button::new(tl!("Not now").to_owned()).show(ui).clicked();
            });
            if later {
                st.wants_model = false;
            }
            if download {
                start_download(st, model, ctx);
            }
            return;
        }
        if let Some((error, text, _)) = &st.message {
            if *error {
                craft::ui::notices::Notice::new(craft::theme::variant::Tone::Bad, text.clone()).show(ui);
            } else {
                Text::new(text.clone()).show(ui);
            }
        }
    });
}

/// The Dictation section of the AI pane's Voice part: model, download, AI clean-up.
pub fn settings_section(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    Section::fixed(tl!("Dictation").to_owned()).show(ui, |ui, _| {
        Text::new(tl!("Hold F5 (fn+F5 on a Mac laptop) or click Home › Dictate, and speak. Whisper writes it down on this computer; nothing you say is sent anywhere.").to_owned()).show(ui);
        with(|st| {
            let entries: Vec<Entry<String>> = Model::ALL
                .iter()
                .map(|m| {
                    let label = if m.installed().is_some() {
                        crate::i18n::fmt(tl!("{model}, downloaded"), &[("model", tl!(m.label()))])
                    } else {
                        format!("{} ({} MB)", tl!(m.label()), m.megabytes())
                    };
                    Entry::new(m.key().to_string(), label)
                })
                .collect();
            if let Some(key) = Select::new(tl!("Speech model:"), Bind::given(st.settings.model.key().to_string()), &entries).show(ui).value().cloned()
                && let Some(m) = Model::from_key(&key)
                && m != st.settings.model
            {
                st.settings.model = m;
                let _ = st.settings.save();
            }
            let model = st.settings.model;
            let mut download = false;
            let mut delete = false;
            let mut flip = false;
            let downloading = st.download.is_some();
            let installed = model.installed().is_some();
            let cleanup = if st.settings.cleanup { tl!("AI clean-up: on") } else { tl!("AI clean-up: off") };
            Row::new().wrap(true).show(ui, |ui, _| {
                if !installed {
                    let label = crate::i18n::fmt(tl!("Download ({size} MB)"), &[("size", &model.megabytes().to_string())]);
                    download = Button::new(label).enabled(!downloading).show(ui).clicked();
                } else {
                    delete = Button::new(tl!("Delete model").to_owned()).show(ui).clicked();
                }
                flip = Button::new(cleanup.to_owned()).show(ui).clicked();
            });
            if download {
                start_download(st, model, &ctx);
            }
            if delete {
                if let Ok(mut slot) = st.loaded.lock() {
                    *slot = None;
                }
                if let Err(e) = model.remove() {
                    say(st, true, e.to_string());
                }
            }
            if flip {
                st.settings.cleanup = !st.settings.cleanup;
                let _ = st.settings.save();
            }
        });
        Text::new(tl!("AI clean-up has your dictation provider fix punctuation, capitals and filler words in what you said, as tracked changes you accept or reject.").to_owned()).show(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(text: &str) -> WordApp {
        crate::ai_ui::install();
        WordApp::new(wordcraft_engine::Session::new(wordcraft_doc::Document::from_text(text)), crate::Services::default())
    }

    #[test]
    fn the_dictate_button_is_a_working_command_now() {
        let mut app = app("Text");
        assert!(app.session.registry.get("tools.dictate").is_some());
        assert!(crate::app::command_board::command_enabled(&app, "tools.dictate"));
        TOGGLE.store(false, Ordering::Relaxed);
        app.run("tools.dictate", json!({})).unwrap();
        assert!(TOGGLE.swap(false, Ordering::Relaxed), "the button asks the window to start");
    }

    #[test]
    fn the_text_before_the_cursor_leaves_objects_out() {
        let mut app = app("Dear Sam,");
        let at = wordcraft_doc::Pos { story: wordcraft_doc::StoryRef::Body, path: wordcraft_doc::Path(vec![0]), off: 9 };
        app.session.sel = wordcraft_engine::Selection { anchor: at.clone(), focus: at };
        assert_eq!(before_cursor(&app), "Dear Sam,");
        assert_eq!(joined_to(&before_cursor(&app), "Thanks."), " Thanks.");
    }
}
