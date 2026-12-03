//! The AI pane (private build): rewrite, review and ask with a chosen provider, accept or reject
//! everything one provider suggested, and the providers' settings.
//!
//! A request runs on a worker thread (`wordcraft_ai::plan_*`); the window keeps drawing and shows
//! the reply as it streams. When the plan arrives it is applied through `ai.applyEdits` or
//! `ai.applyComments`, so it is one undo step of tracked changes or comments by the provider, and
//! a paragraph edited meanwhile is left alone. Keys go straight to the keychain from the masked
//! field; the settings file never sees one. Nothing here logs document text or replies.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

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
use serde_json::json;
use wordcraft_ai::{AiError, AiSettings, Cancel, Citation, CommentPlan, Feature, Kind, ProviderConfig, RewritePlan};
use wordcraft_secrets::{Keychain, Secret, SecretStore};

use crate::WordApp;

/// Which part of the pane is showing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Part {
    #[default]
    Rewrite,
    Review,
    Ask,
    Chart,
    Voice,
    Settings,
}

impl Part {
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "rewrite" => Some(Self::Rewrite),
            // Proofreading is the first thing in the Review part.
            "review" | "proofread" => Some(Self::Review),
            "ask" => Some(Self::Ask),
            "chart" => Some(Self::Chart),
            "voice" => Some(Self::Voice),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }
}

/// One question and its answer in the Ask list.
#[derive(Clone, Debug)]
struct Turn {
    question: String,
    answer: String,
    citations: Vec<Citation>,
    provider: String,
}

enum Done {
    Rewrite(Result<(String, RewritePlan), AiError>),
    Review(Result<(String, Vec<CommentPlan>), AiError>),
    Ask(String, Result<(String, String, Vec<Citation>), AiError>),
    Chart(Result<(String, wordcraft_ai::chart::ChartPlan), AiError>),
    VoiceNotes(Result<String, AiError>),
    Test(String, Result<String, AiError>),
}

enum Msg {
    Text(String),
    Done(Done),
}

/// A request in flight.
struct Job {
    what: &'static str,
    provider: String,
    rx: Receiver<Msg>,
    cancel: Cancel,
    streamed: String,
    document: u64,
}

/// The providers' settings as the pane edits them, before Save.
#[derive(Default)]
struct SettingsForm {
    settings: AiSettings,
    /// The provider being edited, by index.
    editing: Option<usize>,
    /// The key typed for it; wiped once stored.
    key: wordcraft_engine::Password,
    add_kind: String,
    dirty: bool,
}

/// The pane's state.
#[derive(Default)]
pub struct AiUi {
    pub open: bool,
    pub part: Part,
    instruction: String,
    question: String,
    chart_request: String,
    /// The Voice part's notes being edited (`None`: showing the saved notes).
    voice_notes: Option<String>,
    /// Text just dictated, for an AI clean-up of the paragraph it went into.
    cleanup_text: String,
    turns: Vec<Turn>,
    /// A provider chosen in the pane for this window, over the per-feature choice.
    provider: Option<String>,
    job: Option<Job>,
    /// The last outcome: (is an error, message).
    status: Option<(bool, String)>,
    form: Option<SettingsForm>,
}

/// Once per process: the `ai.*` and `chart.fromTable` commands, the settings and keychain they
/// use, and the saved proofing engines (built-in checker, Harper).
pub fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Tests click every button and save files: the fork's settings (proofing engines,
        // version history, writing counts, voice) go to a folder of their own, never the
        // person's.
        #[cfg(test)]
        let _ = wordcraft_control_key::use_settings_dir(std::env::temp_dir().join(format!("wordcraft-ui-tests-{}", std::process::id())));
        wordcraft_proofing::install(wordcraft_proofing::Engines::load());
        wordcraft_ai::register();
        if wordcraft_ai::runtime().is_none() {
            wordcraft_ai::install(wordcraft_ai::Runtime { settings: AiSettings::load(), secrets: Arc::new(Keychain), fixed: None });
        }
        // Voice profiles, learning from changes by the providers' names.
        wordcraft_voice::install(wordcraft_voice::Voices::load(), wordcraft_voice::Voices::file());
        // Brand kits, smart templates, signatures (the Brand pane).
        crate::brand_ui::install();
        // Version history and story tools (the Writer pane).
        crate::writer_ui::install();
        // Dictation (Home › Dictate, hold F5): desktop only.
        #[cfg(not(target_arch = "wasm32"))]
        crate::dictation_ui::install();
        if let Some(rt) = wordcraft_ai::runtime() {
            wordcraft_voice::add_ai_authors(rt.settings.providers.iter().map(|p| p.name.as_str()));
        }
    });
}

/// `ui.ai`: opens or closes the pane, or shows one of its parts (`section`).
pub fn command(app: &mut WordApp, p: &serde_json::Value) -> Result<serde_json::Value, String> {
    if let Some(section) = p.get("section").and_then(|v| v.as_str()) {
        app.ai.part = Part::from_key(section)
            .ok_or_else(|| format!("`section` must be rewrite, proofread, review, ask, chart or settings, not {section:?}"))?;
        app.ai.open = true;
    }
    match p.get("value") {
        Some(serde_json::Value::Bool(v)) => app.ai.open = *v,
        Some(_) => return Err("`value` must be true or false".into()),
        None if p.get("section").is_none() => app.ai.open = !app.ai.open,
        None => {}
    }
    Ok(json!({"open": app.ai.open, "busy": app.ai.job.is_some()}))
}

fn feature_of(what: &str) -> Feature {
    match what {
        "review" => Feature::Review,
        "ask" => Feature::Ask,
        "proofread" => Feature::Proofread,
        "cleanup" => Feature::Dictation,
        "chart" => Feature::Charts,
        "voiceNotes" => Feature::Voice,
        _ => Feature::Edit,
    }
}

/// Starts a request on a worker thread; does nothing while one is running.
fn start(app: &mut WordApp, what: &'static str, ctx: &egui::Context) {
    if app.ai.job.is_some() {
        return;
    }
    let provider = match wordcraft_ai::provider_for(feature_of(what), app.ai.provider.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            if matches!(e, AiError::NotConfigured(_) | AiError::NoKey(_)) {
                app.ai.part = Part::Settings;
            }
            app.ai.status = Some((true, e.to_string()));
            return;
        }
    };
    let mut paras = wordcraft_ai::scope(&app.session, what == "ask");
    let mut instruction_override = None;
    if what == "cleanup" {
        // Only the paragraph the dictation went into.
        let here = app.session.sel.focus.path.clone();
        paras.retain(|p| p.path == here);
        instruction_override = Some(wordcraft_ai::dictation_cleanup_instruction(&app.ai.cleanup_text));
    }
    // A chart reads the cursor's table, else the selection or document, as text.
    let chart_context = if what == "chart" { wordcraft_ai::chart::context(&app.session) } else { String::new() };
    let chart_request = app.ai.chart_request.trim().to_string();
    // The active voice shapes rewrites; its notes are summed up from the profile shown.
    let style = wordcraft_voice::style();
    let voice = wordcraft_voice::voices().active().clone();
    let instruction = app.ai.instruction.clone();
    let question = app.ai.question.trim().to_string();
    let history: Vec<(String, String)> = app.ai.turns.iter().map(|t| (t.question.clone(), t.answer.clone())).collect();
    let (tx, rx) = channel::<Msg>();
    let cancel = Cancel::default();
    let worker_cancel = cancel.clone();
    let name = provider.name().to_string();
    let repaint = ctx.clone();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let spawned = std::thread::Builder::new().name("wordcraft-ai".into()).spawn(move || {
            let stream_tx = tx.clone();
            let stream_ctx = repaint.clone();
            let mut on_text = move |t: &str| {
                let _ = stream_tx.send(Msg::Text(t.to_string()));
                stream_ctx.request_repaint();
            };
            let p = provider.as_ref();
            let author = p.name().to_string();
            let done = match what {
                "review" => Done::Review(wordcraft_ai::plan_review(p, &paras, None, &mut on_text, &worker_cancel).map(|plan| (author, plan))),
                "proofread" => Done::Rewrite(
                    wordcraft_ai::plan_rewrite(p, &paras, wordcraft_ai::PROOFREAD_INSTRUCTION, None, &mut on_text, &worker_cancel)
                        .map(|plan| (author, plan)),
                ),
                "chart" => {
                    Done::Chart(wordcraft_ai::chart::plan(p, &chart_context, &chart_request, &mut on_text, &worker_cancel).map(|plan| (author, plan)))
                }
                "ask" => Done::Ask(
                    question.clone(),
                    wordcraft_ai::ask(p, &paras, &question, &history, &mut on_text, &worker_cancel).map(|(a, c)| (author, a, c)),
                ),
                "test" => Done::Test(
                    author,
                    p.complete(&wordcraft_ai::Request::new("Reply with the single word: ready", "Are you there?", 16), &mut |_| {}, &worker_cancel),
                ),
                "voiceNotes" => Done::VoiceNotes(wordcraft_ai::suggest_voice_notes(p, &voice, &worker_cancel)),
                "cleanup" => Done::Rewrite(
                    wordcraft_ai::plan_rewrite(p, &paras, instruction_override.as_deref().unwrap_or_default(), None, &mut on_text, &worker_cancel)
                        .map(|plan| (author, plan)),
                ),
                _ => Done::Rewrite(
                    wordcraft_ai::plan_rewrite(p, &paras, &instruction, style.as_deref(), &mut on_text, &worker_cancel).map(|plan| (author, plan)),
                ),
            };
            let _ = tx.send(Msg::Done(done));
            repaint.request_repaint();
        });
        if spawned.is_err() {
            app.ai.status = Some((true, tl!("Couldn't start the AI request.").to_owned()));
            return;
        }
        app.ai.status = None;
        app.ai.job = Some(Job { what, provider: name, rx, cancel, streamed: String::new(), document: app.session.document_id() });
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (
            tx,
            rx,
            cancel,
            provider,
            paras,
            instruction,
            question,
            history,
            worker_cancel,
            repaint,
            name,
            chart_context,
            chart_request,
            style,
            voice,
            instruction_override,
        );
        app.ai.status = Some((true, tl!("AI isn't available in the web version.").to_owned()));
    }
}

/// Once per frame: collects a running request's streamed text and, when it is done, applies it.
pub fn tick(app: &mut WordApp) {
    let Some(job) = app.ai.job.as_mut() else { return };
    let mut finished = None;
    loop {
        match job.rx.try_recv() {
            Ok(Msg::Text(t)) => job.streamed.push_str(&t),
            Ok(Msg::Done(done)) => {
                finished = Some(done);
                break;
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                finished = Some(Done::Test(job.provider.clone(), Err(AiError::Cancelled)));
                break;
            }
        }
    }
    let Some(done) = finished else { return };
    let Some(job) = app.ai.job.take() else { return };
    let same_document = job.document == app.session.document_id();
    let outcome: Result<String, String> = match done {
        Done::Rewrite(Ok((author, plan))) if same_document => app.run("ai.applyEdits", json!({"author": author, "edits": plan.edits})).map(|r| {
            let count = r.get("edits").and_then(|v| v.as_u64()).unwrap_or(0).to_string();
            let mut said = crate::i18n::fmt(tl!("{author} suggested {count} changes as tracked changes."), &[("author", &author), ("count", &count)]);
            if r.get("skippedChanged").and_then(|v| v.as_u64()).unwrap_or(0) > 0 {
                said.push(' ');
                said.push_str(tl!("Paragraphs you edited meanwhile were left alone."));
            }
            if !plan.refused.is_empty() {
                said.push(' ');
                said.push_str(&crate::i18n::fmt(tl!("Not used: {what}."), &[("what", &plan.refused.join("; "))]));
            }
            said
        }),
        Done::Review(Ok((author, plan))) if same_document => app.run("ai.applyComments", json!({"author": author, "comments": plan})).map(|r| {
            let n = r.get("comments").and_then(|v| v.as_u64()).unwrap_or(0);
            if n == 0 {
                crate::i18n::fmt(tl!("{author} found nothing to flag."), &[("author", &author)])
            } else {
                crate::i18n::fmt(tl!("{author} added {count} comments."), &[("author", &author), ("count", &n.to_string())])
            }
        }),
        Done::Ask(question, Ok((author, answer, citations))) => {
            app.ai.turns.push(Turn { question, answer, citations, provider: author });
            app.ai.question.clear();
            Ok(String::new())
        }
        Done::Chart(Ok((author, plan))) if same_document => {
            app.run("ai.applyChart", json!({"author": author, "params": plan.params, "unverified": plan.unverified})).map(|_| {
                let mut said = crate::i18n::fmt(tl!("{author} added a chart as a tracked change."), &[("author", &author)]);
                if plan.unverified > 0 {
                    said.push(' ');
                    said.push_str(&crate::i18n::fmt(
                        tl!("{count} of its numbers aren't in the text it read: check them before keeping it."),
                        &[("count", &plan.unverified.to_string())],
                    ));
                }
                said
            })
        }
        Done::VoiceNotes(Ok(notes)) => {
            app.ai.voice_notes = Some(notes);
            Ok(tl!("Suggested notes are in the box: edit them, then Save.").to_owned())
        }
        Done::Test(author, Ok(_)) => Ok(crate::i18n::fmt(tl!("{author} answered: the connection works."), &[("author", &author)])),
        Done::Rewrite(Ok(_)) | Done::Review(Ok(_)) | Done::Chart(Ok(_)) => {
            Err(tl!("The document in this window changed, so nothing was applied.").to_owned())
        }
        Done::Rewrite(Err(e))
        | Done::Review(Err(e))
        | Done::Ask(_, Err(e))
        | Done::Chart(Err(e))
        | Done::VoiceNotes(Err(e))
        | Done::Test(_, Err(e)) => Err(e.to_string()),
    };
    app.ai.status = match outcome {
        Ok(text) if text.is_empty() => None,
        Ok(text) => Some((false, text)),
        Err(text) => Some((true, text)),
    };
}

/// The pane's body.
pub fn pane(app: &mut WordApp, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let configured = wordcraft_ai::runtime().is_some_and(|rt| !rt.settings.providers.is_empty() || rt.fixed.is_some());
    if !configured && app.ai.part != Part::Settings {
        Notice::new(Tone::Info, tl!("Add an AI provider to start: Claude, ChatGPT, Grok, a local Ollama model, or your own endpoint.").to_owned())
            .show(ui);
        if Button::new(tl!("Set up AI…").to_owned()).show(ui).clicked() {
            app.ai.part = Part::Settings;
        }
        return;
    }
    Row::new().wrap(true).show(ui, |ui, _| {
        for (part, label) in [
            (Part::Rewrite, "Rewrite"),
            (Part::Review, "Review"),
            (Part::Ask, "Ask"),
            (Part::Chart, "Chart"),
            (Part::Voice, "Voice"),
            (Part::Settings, "Settings"),
        ] {
            let label = if app.ai.part == part { format!("• {}", tl!(label)) } else { tl!(label).to_owned() };
            if Button::new(label).show(ui).clicked() {
                app.ai.part = part;
            }
        }
    });
    if app.ai.part != Part::Settings {
        provider_picker(app, ui);
    }
    match app.ai.part {
        Part::Rewrite => rewrite(app, ui, &ctx),
        Part::Review => review(app, ui, &ctx),
        Part::Ask => ask(app, ui, &ctx),
        Part::Chart => chart(app, ui, &ctx),
        Part::Voice => voice(app, ui, &ctx),
        Part::Settings => settings(app, ui, &ctx),
    }
    progress(app, ui);
    if let Some((error, text)) = app.ai.status.clone() {
        Notice::new(if error { Tone::Bad } else { Tone::Good }, text).show(ui);
    }
}

/// Which provider this window uses: the per-feature choice, or one picked here.
fn provider_picker(app: &mut WordApp, ui: &mut Ui) {
    let Some(rt) = wordcraft_ai::runtime() else { return };
    if rt.settings.providers.len() < 2 {
        return;
    }
    let mut entries = vec![Entry::new(String::new(), tl!("Default for each task").to_owned())];
    entries.extend(rt.settings.providers.iter().map(|p| Entry::new(p.id.clone(), p.name.clone())));
    let current = app.ai.provider.clone().unwrap_or_default();
    if let Some(picked) = Select::new(tl!("Provider:"), Bind::given(current), &entries).show(ui).value().cloned() {
        app.ai.provider = (!picked.is_empty()).then_some(picked);
    }
}

fn busy(app: &WordApp) -> bool {
    app.ai.job.is_some()
}

const PRESETS: [(&str, &str); 6] = [
    ("Tighten", "Tighten this: cut filler and repetition, keep every fact."),
    ("Friendlier", "Make this friendlier and warmer without changing what it says."),
    ("More formal", "Make this more formal and professional."),
    ("Shorter", "Make this about a third shorter, keeping the key points."),
    ("Fix grammar", "Fix spelling, grammar and punctuation only. Change nothing else."),
    ("Plain English", "Rewrite this in plain English for a general reader."),
];

fn rewrite(app: &mut WordApp, ui: &mut Ui, ctx: &egui::Context) {
    let (a, b) = app.session.sel.ordered();
    let scope = if a == b { tl!("Rewrites the whole document.") } else { tl!("Rewrites the paragraphs in the selection.") };
    Text::new(scope.to_owned()).show(ui);
    Text::new(tl!("Every change arrives as a tracked change you can accept or reject.").to_owned()).show(ui);
    let mut instruction = std::mem::take(&mut app.ai.instruction);
    TextField::new(tl!("Instruction"), Bind::bound(&mut instruction))
        .lines(2)
        .max_lines(6)
        .placeholder(tl!("Tell the AI what to do, e.g. make it friendlier").to_owned())
        .show(ui);
    app.ai.instruction = instruction;
    let mut run_preset = None;
    let idle = !busy(app);
    Row::new().wrap(true).show(ui, |ui, _| {
        for (label, text) in PRESETS {
            if Button::new(tl!(label).to_owned()).enabled(idle).show(ui).clicked() {
                run_preset = Some(text);
            }
        }
    });
    if let Some(text) = run_preset {
        app.ai.instruction = tl!(text).to_owned();
        start(app, "rewrite", ctx);
    }
    let ready = !app.ai.instruction.trim().is_empty() && !busy(app);
    if Button::new(tl!("Rewrite").to_owned()).enabled(ready).show(ui).clicked() {
        start(app, "rewrite", ctx);
    }
    ai_changes(app, ui);
}

fn review(app: &mut WordApp, ui: &mut Ui, ctx: &egui::Context) {
    Section::fixed(tl!("Proofread").to_owned()).show(ui, |ui, _| {
        Text::new(tl!("Fixes spelling, grammar and punctuation only, as tracked changes. Wording and style stay as they are.").to_owned()).show(ui);
        let (a, b) = app.session.sel.ordered();
        let label = if a == b { tl!("Proofread document") } else { tl!("Proofread selection") };
        if Button::new(label.to_owned()).enabled(!busy(app)).show(ui).clicked() {
            start(app, "proofread", ctx);
        }
    });
    Text::new(tl!("Adds comments for contradictions, numbers that don't match tables, unclear sentences and missing references. Nothing in the text changes.").to_owned())
        .show(ui);
    let (a, b) = app.session.sel.ordered();
    let label = if a == b { tl!("Review document") } else { tl!("Review selection") };
    if Button::new(label.to_owned()).enabled(!busy(app)).show(ui).clicked() {
        start(app, "review", ctx);
    }
}

/// Asks the dictation provider to tidy `dictated` in the cursor's paragraph, as tracked changes.
/// `Err`: why it can't (no provider, or another AI request running).
pub fn start_cleanup(app: &mut WordApp, ctx: &egui::Context, dictated: String) -> Result<(), String> {
    if busy(app) {
        return Err(tl!("Another AI request is running, so the dictation wasn't tidied.").to_owned());
    }
    wordcraft_ai::provider_for(Feature::Dictation, app.ai.provider.as_deref()).map_err(|e| e.to_string())?;
    app.ai.cleanup_text = dictated;
    start(app, "cleanup", ctx);
    Ok(())
}

/// The Voice part: the active profile's notes and what it learned, and the profiles.
fn voice(app: &mut WordApp, ui: &mut Ui, ctx: &egui::Context) {
    let voices = wordcraft_voice::voices();
    let profile = voices.active().clone();
    Text::new(
        tl!("Your voice goes with every AI rewrite. It learns from the AI changes you keep, edit or reject; your own and other people's changes are never used.")
            .to_owned(),
    )
    .show(ui);
    if voices.profiles.len() > 1 {
        let entries: Vec<Entry<String>> = voices.profiles.iter().enumerate().map(|(i, p)| Entry::new(i.to_string(), p.name.clone())).collect();
        if let Some(picked) = Select::new(tl!("Profile:"), Bind::given(voices.active.to_string()), &entries).show(ui).value().cloned()
            && let Ok(i) = picked.parse::<usize>()
            && i != voices.active
        {
            let _ = app.run("voice.activate", json!({"profile": i}));
            app.ai.voice_notes = None;
        }
    }
    Text::new(crate::i18n::fmt(
        tl!("{name}: kept {kept}, edited {edited}, rejected {rejected}."),
        &[
            ("name", &profile.name),
            ("kept", &profile.kept.to_string()),
            ("edited", &profile.edited.to_string()),
            ("rejected", &profile.rejected.to_string()),
        ],
    ))
    .show(ui);
    let mut notes = app.ai.voice_notes.clone().unwrap_or_else(|| profile.notes.clone());
    TextField::new(tl!("How you write"), Bind::bound(&mut notes))
        .lines(4)
        .max_lines(12)
        .placeholder(tl!("e.g. Short sentences. Plain words. British spelling. No exclamation marks.").to_owned())
        .show(ui);
    if notes != profile.notes || app.ai.voice_notes.is_some() {
        app.ai.voice_notes = Some(notes);
    }
    let edited = app.ai.voice_notes.as_ref().is_some_and(|n| *n != profile.notes);
    Row::new().wrap(true).show(ui, |ui, _| {
        if Button::new(tl!("Save").to_owned()).enabled(edited).show(ui).clicked()
            && let Some(n) = app.ai.voice_notes.take()
        {
            app.ai.status = app.run("voice.update", json!({"notes": n})).err().map(|e| (true, e));
        }
        let has_examples = !profile.examples.is_empty();
        if Button::new(tl!("Suggest notes from my choices").to_owned()).enabled(has_examples && !busy(app)).show(ui).clicked() {
            start(app, "voiceNotes", ctx);
        }
        let learn = if profile.learn { tl!("Learning: on") } else { tl!("Learning: off") };
        if Button::new(learn.to_owned()).show(ui).clicked() {
            let _ = app.run("voice.update", json!({"learn": !profile.learn}));
        }
    });
    if !profile.examples.is_empty() {
        Section::fixed(tl!("Learned from").to_owned()).show(ui, |ui, _| {
            let mut forget = None;
            let start = profile.examples.len().saturating_sub(10);
            for (i, e) in profile.examples.iter().enumerate().skip(start).rev() {
                let line = match e.choice {
                    wordcraft_voice::Choice::Kept => {
                        crate::i18n::fmt(tl!("Kept: \"{before}\" became \"{after}\""), &[("before", &e.before), ("after", &e.proposed)])
                    }
                    wordcraft_voice::Choice::Edited => {
                        crate::i18n::fmt(tl!("Edited: \"{before}\" to \"{after}\""), &[("before", &e.proposed), ("after", &e.after)])
                    }
                    wordcraft_voice::Choice::Rejected => {
                        crate::i18n::fmt(tl!("Rejected: \"{before}\" as \"{after}\""), &[("before", &e.before), ("after", &e.proposed)])
                    }
                };
                Row::new().wrap(true).show(ui, |ui, _| {
                    Text::new(line.clone()).show(ui);
                    if Button::new(tl!("Forget").to_owned()).show(ui).clicked() {
                        forget = Some(i);
                    }
                });
            }
            if let Some(i) = forget {
                let _ = app.run("voice.forget", json!({"example": i}));
            }
        });
    }
    Section::fixed(tl!("Profiles").to_owned()).show(ui, |ui, _| {
        Row::new().wrap(true).show(ui, |ui, _| {
            if Button::new(tl!("New profile").to_owned()).show(ui).clicked() {
                let name = crate::i18n::fmt(tl!("Voice {n}"), &[("n", &(voices.profiles.len() + 1).to_string())]);
                let _ = app.run("voice.add", json!({"name": name}));
                app.ai.voice_notes = None;
            }
            if Button::new(tl!("Reset what it learned").to_owned())
                .enabled(!profile.examples.is_empty() || profile.kept + profile.edited + profile.rejected > 0)
                .show(ui)
                .clicked()
            {
                let _ = app.run("voice.reset", json!({}));
            }
            if voices.profiles.len() > 1 && Button::new(tl!("Delete profile").to_owned()).show(ui).clicked() {
                let _ = app.run("voice.remove", json!({"profile": voices.active}));
                app.ai.voice_notes = None;
            }
        });
        Text::new(tl!("Kept on this computer only, in voice.json in the settings folder.").to_owned()).show(ui);
    });
    #[cfg(not(target_arch = "wasm32"))]
    crate::dictation_ui::settings_section(ui);
}

fn chart(app: &mut WordApp, ui: &mut Ui, ctx: &egui::Context) {
    let in_table = wordcraft_charts::cursor_table(&app.session).is_some();
    let source = if in_table {
        tl!("Reads the table the cursor is in. The chart goes on a new line under it.")
    } else {
        tl!("Reads the selected text, or the whole document. Put the cursor in a table to chart that table.")
    };
    Text::new(source.to_owned()).show(ui);
    Text::new(tl!("The chart arrives as a tracked change. Numbers the AI didn't find in the text are pointed out.").to_owned()).show(ui);
    let mut request = std::mem::take(&mut app.ai.chart_request);
    TextField::new(tl!("Chart"), Bind::bound(&mut request))
        .lines(2)
        .max_lines(4)
        .placeholder(tl!("e.g. monthly sales as a line chart").to_owned())
        .show(ui);
    app.ai.chart_request = request;
    let ready = !app.ai.chart_request.trim().is_empty() && !busy(app);
    if Button::new(tl!("Build chart").to_owned()).enabled(ready).show(ui).clicked() {
        start(app, "chart", ctx);
    }
    Section::fixed(tl!("Without AI").to_owned()).show(ui, |ui, _| {
        Text::new(
            tl!("Chart from Table makes a column chart straight from the table's numbers: first row as series names, first column as labels.")
                .to_owned(),
        )
        .show(ui);
        if Button::new(tl!("Chart from Table").to_owned()).enabled(in_table).show(ui).clicked() {
            app.ai.status = match app.run("chart.fromTable", json!({})) {
                Ok(_) => Some((false, tl!("Chart added under the table. Chart Design changes its type and look.").to_owned())),
                Err(e) => Some((true, e)),
            };
        }
    });
}

fn ask(app: &mut WordApp, ui: &mut Ui, ctx: &egui::Context) {
    Text::new(tl!("Ask about this document. Answers cite paragraphs: click one to go there.").to_owned()).show(ui);
    let turns = app.ai.turns.clone();
    for turn in &turns {
        Section::fixed(turn.question.clone()).show(ui, |ui, _| {
            Text::new(turn.answer.clone()).show(ui);
            Row::new().wrap(true).show(ui, |ui, _| {
                for c in &turn.citations {
                    if Button::new(format!("¶{}", c.paragraph)).show(ui).clicked() {
                        let _ = app.run("ai.goToCitation", json!({"paragraph": c.paragraph, "snippet": c.snippet}));
                    }
                }
            });
            Text::new(crate::i18n::fmt(tl!("Answered by {author}"), &[("author", &turn.provider)])).show(ui);
        });
    }
    let mut question = std::mem::take(&mut app.ai.question);
    TextField::new(tl!("Question"), Bind::bound(&mut question))
        .lines(1)
        .max_lines(4)
        .placeholder(tl!("What does this document say about…").to_owned())
        .show(ui);
    app.ai.question = question;
    let ready = !app.ai.question.trim().is_empty() && !busy(app);
    let idle = !busy(app);
    let mut asked = false;
    let mut clear = false;
    Row::new().wrap(true).show(ui, |ui, _| {
        asked = Button::new(tl!("Ask").to_owned()).enabled(ready).show(ui).clicked();
        clear = !turns.is_empty() && Button::new(tl!("Clear").to_owned()).enabled(idle).show(ui).clicked();
    });
    if asked {
        start(app, "ask", ctx);
    }
    if clear {
        app.ai.turns.clear();
    }
}

/// Accept or reject everything the current provider suggested.
fn ai_changes(app: &mut WordApp, ui: &mut Ui) {
    let Ok(provider) = wordcraft_ai::provider_for(Feature::Edit, app.ai.provider.as_deref()) else { return };
    let author = provider.name().to_string();
    let pending = app
        .session
        .run("review.changes", &json!({}))
        .ok()
        .and_then(|v| v.as_array().map(|a| a.iter().filter(|c| c.get("author").and_then(|x| x.as_str()) == Some(author.as_str())).count()))
        .unwrap_or(0);
    if pending == 0 {
        return;
    }
    let idle = !busy(app);
    let mut chosen = None;
    Section::fixed(crate::i18n::fmt(tl!("{count} changes by {author}"), &[("count", &pending.to_string()), ("author", &author)])).show(
        ui,
        |ui, _| {
            Row::new().wrap(true).show(ui, |ui, _| {
                if Button::new(tl!("Accept all").to_owned()).enabled(idle).show(ui).clicked() {
                    chosen = Some("review.acceptByAuthor");
                }
                if Button::new(tl!("Reject all").to_owned()).enabled(idle).show(ui).clicked() {
                    chosen = Some("review.rejectByAuthor");
                }
            });
        },
    );
    if let Some(command) = chosen {
        app.ai.status = app.run(command, json!({"author": author})).err().map(|e| (true, e));
    }
}

/// While a request runs: who it went to, what has streamed so far (for Ask), and Cancel.
fn progress(app: &mut WordApp, ui: &mut Ui) {
    let Some(job) = app.ai.job.as_ref() else { return };
    let what = match job.what {
        "review" => tl!("Reviewing"),
        "ask" => tl!("Answering"),
        "test" => tl!("Testing the connection"),
        "proofread" => tl!("Proofreading"),
        "chart" => tl!("Building a chart"),
        "voiceNotes" => tl!("Summing up your voice"),
        "cleanup" => tl!("Tidying your dictation"),
        _ => tl!("Rewriting"),
    };
    Text::new(crate::i18n::fmt(tl!("{what} with {author}…"), &[("what", what), ("author", &job.provider)])).show(ui);
    if job.what == "ask" && !job.streamed.is_empty() {
        Text::new(job.streamed.clone()).show(ui);
    }
    if Button::new(tl!("Cancel").to_owned()).show(ui).clicked() {
        job.cancel.cancel();
    }
}

// ---------------------------------------------------------------- settings

fn kind_key(kind: Kind) -> &'static str {
    match kind {
        Kind::Anthropic => "anthropic",
        Kind::OpenAi => "openAi",
        Kind::Xai => "xai",
        Kind::Ollama => "ollama",
        Kind::Custom => "custom",
    }
}

fn new_id(settings: &AiSettings, kind: Kind) -> String {
    let base = match kind {
        Kind::Anthropic => "claude",
        Kind::OpenAi => "chatgpt",
        Kind::Xai => "grok",
        Kind::Ollama => "ollama",
        Kind::Custom => "custom",
    };
    (1..100)
        .map(|n| if n == 1 { base.to_string() } else { format!("{base}{n}") })
        .find(|id| settings.get(id).is_none())
        .unwrap_or_else(|| base.to_string())
}

fn settings(app: &mut WordApp, ui: &mut Ui, ctx: &egui::Context) {
    let mut form = app.ai.form.take().unwrap_or_else(|| SettingsForm {
        settings: wordcraft_ai::runtime().map(|rt| rt.settings.clone()).unwrap_or_else(AiSettings::load),
        add_kind: "anthropic".into(),
        ..Default::default()
    });
    Text::new(
        tl!("Keys are kept in this computer's keychain, never in documents or settings files. Nothing is sent until you use an AI command.")
            .to_owned(),
    )
    .show(ui);
    let mut remove = None;
    let mut test = None;
    let idle = !busy(app);
    for i in 0..form.settings.providers.len() {
        let Some(p) = form.settings.providers.get(i).cloned() else { continue };
        let has_key = Keychain.has(&p.key_id());
        let is_default = form.settings.default.as_deref() == Some(p.id.as_str()) || (form.settings.default.is_none() && i == 0);
        let title = if is_default { format!("{} ({})", p.name, tl!("default")) } else { p.name.clone() };
        Section::fixed(title).show(ui, |ui, _| {
            let key_state = if has_key {
                tl!("key stored")
            } else if p.is_local() || !p.kind.needs_key() {
                tl!("no key needed")
            } else {
                tl!("no key yet")
            };
            Text::new(format!("{} · {} · {}", tl!(p.kind.label()), p.model, key_state)).show(ui);
            Row::new().wrap(true).show(ui, |ui, _| {
                if Button::new(tl!("Edit").to_owned()).show(ui).clicked() {
                    form.editing = Some(i);
                    form.key = wordcraft_engine::Password::default();
                }
                if !is_default && Button::new(tl!("Make default").to_owned()).show(ui).clicked() {
                    form.settings.default = Some(p.id.clone());
                    form.dirty = true;
                }
                if Button::new(tl!("Test").to_owned()).enabled(idle && !form.dirty).show(ui).clicked() {
                    test = Some(p.id.clone());
                }
                if Button::new(tl!("Remove").to_owned()).show(ui).clicked() {
                    remove = Some(i);
                }
            });
            if form.editing == Some(i) {
                edit_provider(&mut form, ui, i);
            }
        });
    }
    if let Some(i) = remove {
        let gone = form.settings.providers.remove(i);
        let _ = Keychain.delete(&gone.key_id());
        if form.settings.default.as_deref() == Some(gone.id.as_str()) {
            form.settings.default = None;
        }
        form.settings.features.retain(|_, id| *id != gone.id);
        form.editing = None;
        form.dirty = true;
    }
    Section::fixed(tl!("Add a provider").to_owned()).show(ui, |ui, _| {
        let entries: Vec<Entry<String>> = Kind::ALL.iter().map(|k| Entry::new(kind_key(*k).to_string(), tl!(k.label()).to_string())).collect();
        if let Some(picked) = Select::new(tl!("Provider:"), Bind::given(form.add_kind.clone()), &entries).show(ui).value().cloned() {
            form.add_kind = picked;
        }
        if Button::new(tl!("Add").to_owned()).show(ui).clicked() {
            let kind = Kind::ALL.into_iter().find(|k| kind_key(*k) == form.add_kind).unwrap_or(Kind::Anthropic);
            let id = new_id(&form.settings, kind);
            form.settings.providers.push(ProviderConfig::new(kind, id));
            form.editing = Some(form.settings.providers.len() - 1);
            form.dirty = true;
        }
    });
    if form.settings.providers.len() > 1 {
        Section::fixed(tl!("Provider for each task").to_owned()).show(ui, |ui, _| {
            let mut entries = vec![Entry::new(String::new(), tl!("Default").to_owned())];
            entries.extend(form.settings.providers.iter().map(|p| Entry::new(p.id.clone(), p.name.clone())));
            for feature in Feature::ALL {
                let current = form.settings.features.get(feature.key()).cloned().unwrap_or_default();
                if let Some(picked) = Select::new(tl!(feature.label()), Bind::given(current), &entries).show(ui).value().cloned() {
                    if picked.is_empty() {
                        form.settings.features.remove(feature.key());
                    } else {
                        form.settings.features.insert(feature.key().to_string(), picked);
                    }
                    form.dirty = true;
                }
            }
        });
    }
    if form.dirty {
        let mut save = false;
        let mut discard = false;
        Row::new().wrap(true).show(ui, |ui, _| {
            save = Button::new(tl!("Save settings").to_owned()).show(ui).clicked();
            discard = Button::new(tl!("Discard changes").to_owned()).show(ui).clicked();
        });
        if save {
            match form.settings.save() {
                Ok(()) => {
                    wordcraft_ai::set_settings(form.settings.clone());
                    form.dirty = false;
                    app.ai.status = Some((false, tl!("AI settings saved.").to_owned()));
                }
                Err(e) => app.ai.status = Some((true, e)),
            }
        }
        if discard {
            form.settings = wordcraft_ai::runtime().map(|rt| rt.settings.clone()).unwrap_or_default();
            form.editing = None;
            form.dirty = false;
        }
    }
    app.ai.form = Some(form);
    if let Some(id) = test {
        let chosen = app.ai.provider.replace(id);
        start(app, "test", ctx);
        app.ai.provider = chosen;
    }
}

/// The fields of the provider being edited, and its key.
fn edit_provider(form: &mut SettingsForm, ui: &mut Ui, i: usize) {
    let Some(p) = form.settings.providers.get_mut(i) else { return };
    let before = p.clone();
    TextField::new(tl!("Name on its changes and comments"), Bind::bound(&mut p.name)).show(ui);
    TextField::new(tl!("Model"), Bind::bound(&mut p.model)).show(ui);
    TextField::new(tl!("Address"), Bind::bound(&mut p.base_url)).show(ui);
    if *p != before {
        form.dirty = true;
    }
    let id = p.key_id();
    let local = p.is_local();
    if let Err(problem) = p.validate() {
        Notice::new(Tone::Warn, problem).show(ui);
    }
    if !local {
        TextField::new(tl!("API key"), Bind::bound(form.key.as_mut_string()))
            .masked()
            .placeholder(tl!("Paste the key; it goes straight to the keychain").to_owned())
            .show(ui);
        let mut store = false;
        let mut forget = false;
        let typed = !form.key.as_str().trim().is_empty();
        Row::new().wrap(true).show(ui, |ui, _| {
            store = Button::new(tl!("Store key").to_owned()).enabled(typed).show(ui).clicked();
            forget = Keychain.has(&id) && Button::new(tl!("Forget key").to_owned()).show(ui).clicked();
        });
        if store {
            let stored = Keychain.set(&id, &Secret::new(form.key.as_str().trim()));
            form.key = wordcraft_engine::Password::default();
            if let Err(e) = stored {
                Notice::new(Tone::Bad, e.to_string()).show(ui);
            }
        }
        if forget {
            let _ = Keychain.delete(&id);
        }
    }
    if Button::new(tl!("Done").to_owned()).show(ui).clicked() {
        form.editing = None;
        form.key = wordcraft_engine::Password::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rewrite started from the pane with a test provider runs on a worker and lands, through the
    /// per-frame tick, as tracked changes by that provider.
    #[test]
    fn the_pane_runs_a_rewrite_on_a_worker_and_applies_it_as_tracked_changes() {
        install();
        let mock = Arc::new(wordcraft_ai::MockProvider::new("Claude", vec![r#"[{"paragraph": 1, "text": "A calm sentence."}]"#]));
        wordcraft_ai::install(wordcraft_ai::Runtime {
            settings: AiSettings::default(),
            secrets: Arc::new(wordcraft_secrets::MemoryStore::new()),
            fixed: Some(mock),
        });
        let session = wordcraft_engine::Session::new(wordcraft_doc::Document::from_text("A loud sentence."));
        let mut app = WordApp::new(session, crate::Services::default());
        let ctx = egui::Context::default();
        app.ai.instruction = "Calmer".into();
        start(&mut app, "rewrite", &ctx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.ai.job.is_some() {
            assert!(std::time::Instant::now() < deadline, "the worker never finished");
            tick(&mut app);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.ai.status.as_ref().map(|s| s.0), Some(false), "{:?}", app.ai.status);
        let changes = app.session.run("review.changes", &json!({})).unwrap();
        let list = changes.as_array().unwrap();
        assert!(!list.is_empty() && list.iter().all(|c| c["author"] == "Claude"), "{list:?}");
    }
}
