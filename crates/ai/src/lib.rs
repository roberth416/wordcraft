//! AI in WordCraft (private build): providers, AI edits as tracked changes, AI review comments
//! and questions answered with cited paragraphs.
//!
//! - [`provider`]: Claude (Anthropic), ChatGPT (OpenAI), Grok (xAI), Ollama and any
//!   OpenAI-compatible endpoint; streaming; keys from the keychain ([`wordcraft_secrets`]).
//! - [`features`]: what is sent and how replies become edits, comments and citations.
//! - This file: the settings file, the runtime the app installs, the blocking "plan" functions
//!   the window runs on a worker thread, and the `ai.*` commands the CLI, MCP server and control
//!   channel use.
//!
//! Every document change goes through the engine's `review.replaceRange` and
//! `review.commentRange` under the provider's name, so it is a tracked change or a comment you
//! can accept or reject. Nothing here edits a document any other way, and nothing here logs a
//! prompt, a reply, document text or a key.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod chart;
pub mod features;
pub mod provider;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordcraft_doc::{Path, Pos, StoryRef};
use wordcraft_engine::cmd::fork::call;
use wordcraft_engine::cmd::{parse_pos, pos_json};
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Session};
use wordcraft_secrets::SecretStore;

pub use features::{Citation, CommentPlan, Edit, Para, RewritePlan};
pub use provider::{AiError, Cancel, Kind, MockProvider, Provider, ProviderConfig, Request};

/// What an AI provider is used for; each can have its own provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feature {
    Edit,
    Review,
    Ask,
    Proofread,
    Charts,
    Voice,
    Dictation,
}

impl Feature {
    pub const ALL: [Feature; 7] =
        [Feature::Edit, Feature::Review, Feature::Ask, Feature::Proofread, Feature::Charts, Feature::Voice, Feature::Dictation];

    /// Its key in `ai.json`.
    pub fn key(self) -> &'static str {
        match self {
            Feature::Edit => "edit",
            Feature::Review => "review",
            Feature::Ask => "ask",
            Feature::Proofread => "proofread",
            Feature::Charts => "charts",
            Feature::Voice => "voice",
            Feature::Dictation => "dictation",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Feature::Edit => "Rewriting",
            Feature::Review => "AI review",
            Feature::Ask => "Ask your document",
            Feature::Proofread => "AI proofreading",
            Feature::Charts => "Charts",
            Feature::Voice => "Voice profiles",
            Feature::Dictation => "Dictation cleanup",
        }
    }
}

// ---------------------------------------------------------------- settings

/// `ai.json` in WordCraft's settings folder: the providers, the default, and a provider per
/// feature. No key is ever written here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AiSettings {
    pub providers: Vec<ProviderConfig>,
    pub default: Option<String>,
    /// Feature key → provider id.
    pub features: BTreeMap<String, String>,
}

impl AiSettings {
    /// Where the settings live: `<settings folder>/ai.json`.
    pub fn file() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("ai.json"))
    }

    /// The saved settings, or none when there are none or they can't be read.
    pub fn load() -> Self {
        Self::file().and_then(|f| Self::load_from(&f).ok()).unwrap_or_default()
    }

    pub fn load_from(path: &FsPath) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|e| format!("ai.json can't be read: {e}"))
    }

    pub fn save(&self) -> Result<(), String> {
        let file = Self::file().ok_or("there is no settings folder")?;
        self.save_to(&file)
    }

    /// Writes the settings through a temporary file, so a crash never leaves half a file.
    pub fn save_to(&self, path: &FsPath) -> Result<(), String> {
        self.validate()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// Unique, valid providers, and a default and per-feature choices that name one of them.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        for p in &self.providers {
            p.validate().map_err(|e| format!("{}: {e}", p.name))?;
            if !seen.insert(p.id.as_str()) {
                return Err(format!("two providers share the id {:?}", p.id));
            }
        }
        for id in self.default.iter().chain(self.features.values()) {
            if !seen.contains(id.as_str()) {
                return Err(format!("no provider has the id {id:?}"));
            }
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// The provider for `feature`: the one asked for, else the feature's own, else the default,
    /// else the first.
    pub fn provider_for(&self, feature: Feature, requested: Option<&str>) -> Option<&ProviderConfig> {
        requested
            .and_then(|id| self.get(id))
            .or_else(|| self.features.get(feature.key()).and_then(|id| self.get(id)))
            .or_else(|| self.default.as_deref().and_then(|id| self.get(id)))
            .or_else(|| self.providers.first())
    }
}

// ---------------------------------------------------------------- runtime

/// What the AI commands use: the settings, where keys are kept, and (for tests and demos) one
/// fixed provider that answers everything.
pub struct Runtime {
    pub settings: AiSettings,
    pub secrets: Arc<dyn SecretStore>,
    pub fixed: Option<Arc<dyn Provider>>,
}

static RUNTIME: RwLock<Option<Arc<Runtime>>> = RwLock::new(None);

/// Sets the runtime every AI command and window feature uses.
pub fn install(runtime: Runtime) {
    if let Ok(mut slot) = RUNTIME.write() {
        *slot = Some(Arc::new(runtime));
    }
}

/// Replaces the settings, keeping the key store (after Settings › AI saves).
pub fn set_settings(settings: AiSettings) {
    if let Ok(mut slot) = RUNTIME.write() {
        let (secrets, fixed) = match slot.as_ref() {
            Some(rt) => (rt.secrets.clone(), rt.fixed.clone()),
            None => (Arc::new(wordcraft_secrets::Keychain) as Arc<dyn SecretStore>, None),
        };
        *slot = Some(Arc::new(Runtime { settings, secrets, fixed }));
    }
}

pub fn runtime() -> Option<Arc<Runtime>> {
    RUNTIME.read().ok().and_then(|r| r.clone())
}

/// The provider to use for `feature`, connected and ready.
pub fn provider_for(feature: Feature, requested: Option<&str>) -> Result<Arc<dyn Provider>, AiError> {
    let rt =
        runtime().ok_or_else(|| AiError::NotConfigured("add a provider in Review › AI › AI Settings (or ai.json in the settings folder)".into()))?;
    if let Some(fixed) = &rt.fixed {
        return Ok(fixed.clone());
    }
    let config = rt
        .settings
        .provider_for(feature, requested)
        .ok_or_else(|| AiError::NotConfigured("add a provider in Review › AI › AI Settings (or ai.json in the settings folder)".into()))?;
    provider::connect(config, rt.secrets.as_ref())
}

/// Adds the `ai.*` commands, and `chart.fromTable` that the AI chart builder works with, to
/// every command registry made after this call.
pub fn register() {
    wordcraft_charts::register();
    wordcraft_engine::cmd::fork::register(specs());
}

// ---------------------------------------------------------------- planning (blocking)

/// The paragraphs a feature works on: the selection's paragraphs, or all of them.
pub fn scope(s: &Session, whole_document: bool) -> Vec<Para> {
    let paras = features::paragraphs(&s.doc);
    let (a, b) = s.sel.ordered();
    if whole_document || a == b || a.story != StoryRef::Body {
        return paras;
    }
    features::between(&paras, &a.path, &b.path).into_iter().cloned().collect()
}

/// Asks `provider` to rewrite `paras` per `instruction` and returns the word edits. Blocking:
/// run it on a worker thread in the window.
pub fn plan_rewrite(
    provider: &dyn Provider,
    paras: &[Para],
    instruction: &str,
    style: Option<&str>,
    on_text: &mut dyn FnMut(&str),
    cancel: &Cancel,
) -> Result<RewritePlan, AiError> {
    if instruction.trim().is_empty() {
        return Err(AiError::BadReply("say what to do with the text".into()));
    }
    let refs: Vec<&Para> = paras.iter().collect();
    if !refs.iter().any(|p| p.editable) {
        return Err(AiError::BadReply("nothing here can be rewritten: every paragraph has a picture, field or pending change".into()));
    }
    let mut plan = RewritePlan::default();
    for chunk in features::chunks(&refs) {
        if !chunk.iter().any(|p| p.editable) {
            continue;
        }
        let reply = provider.complete(&features::rewrite_request(&chunk, instruction, style), on_text, cancel)?;
        let part = features::plan_rewrite(&chunk, &reply)?;
        plan.edits.extend(part.edits);
        plan.changed.extend(part.changed);
        plan.refused.extend(part.refused);
    }
    Ok(plan)
}

/// Asks `provider` to review `paras` and returns the comments to add. Blocking.
pub fn plan_review(
    provider: &dyn Provider,
    paras: &[Para],
    style: Option<&str>,
    on_text: &mut dyn FnMut(&str),
    cancel: &Cancel,
) -> Result<Vec<CommentPlan>, AiError> {
    let refs: Vec<&Para> = paras.iter().collect();
    let reply = provider.complete(&features::review_request(&refs, style), on_text, cancel)?;
    features::plan_review(&refs, &reply)
}

/// Asks `provider` `question` about `paras`; returns the answer and the paragraphs it cites.
/// Blocking; `on_text` receives the answer as it streams.
pub fn ask(
    provider: &dyn Provider,
    paras: &[Para],
    question: &str,
    history: &[(String, String)],
    on_text: &mut dyn FnMut(&str),
    cancel: &Cancel,
) -> Result<(String, Vec<Citation>), AiError> {
    if question.trim().is_empty() {
        return Err(AiError::BadReply("ask a question".into()));
    }
    let refs: Vec<&Para> = paras.iter().collect();
    let answer = provider.complete(&features::ask_request(&refs, question, history), on_text, cancel)?;
    let cites = features::citations(&answer, paras);
    Ok((answer, cites))
}

// ---------------------------------------------------------------- applying

fn ai_error(e: AiError) -> CmdError {
    match e {
        AiError::BadReply(m) if m.starts_with("say ") || m.starts_with("ask ") || m.starts_with("nothing here") => CmdError::Params(m),
        other => CmdError::Failed(other.to_string()),
    }
}

fn body_pos(path: &[u32], off: usize) -> Value {
    pos_json(&Pos { story: StoryRef::Body, path: Path(path.to_vec()), off })
}

/// The paragraphs (by path) whose text is still what a plan expected.
fn unchanged<'a>(s: &Session, expect: impl Iterator<Item = (&'a Vec<u32>, &'a String)>) -> (BTreeSet<Vec<u32>>, Vec<Vec<u32>>) {
    let mut ok = BTreeSet::new();
    let mut stale = Vec::new();
    for (path, text) in expect {
        if ok.contains(path) || stale.contains(path) {
            continue;
        }
        match s.doc.para(StoryRef::Body, &Path(path.clone())) {
            Some(p) if &p.text == text => {
                ok.insert(path.clone());
            }
            _ => stale.push(path.clone()),
        }
    }
    (ok, stale)
}

/// Applies `edits` as tracked replacements by `author`, from the end of the document backwards
/// (a tracked replacement moves the offsets after it). A paragraph that changed since the plan
/// was made is skipped whole and reported.
pub fn apply_edits(s: &mut Session, author: &str, edits: &[Edit]) -> CmdResult {
    let (ok, stale) = unchanged(s, edits.iter().map(|e| (&e.path, &e.expect)));
    let mut todo: Vec<&Edit> = edits.iter().filter(|e| ok.contains(&e.path)).collect();
    todo.sort_by(|a, b| (&b.path, b.start).cmp(&(&a.path, a.start)));
    // Voice profiles learn whether these are kept, edited or rejected.
    wordcraft_voice::note_proposals(author, todo.iter().map(|e| (e.expect.get(e.start..e.end).unwrap_or("").to_string(), e.text.clone())));
    for e in &todo {
        call(
            s,
            "review.replaceRange",
            &json!({"anchor": body_pos(&e.path, e.start), "focus": body_pos(&e.path, e.end), "text": e.text, "author": author}),
        )?;
    }
    Ok(json!({"author": author, "edits": todo.len(), "paragraphs": ok.len(), "skippedChanged": stale.len()}))
}

/// Adds `comments` by `author`, last first, skipping paragraphs that changed since the plan.
pub fn apply_comments(s: &mut Session, author: &str, comments: &[CommentPlan]) -> CmdResult {
    let (ok, stale) = unchanged(s, comments.iter().map(|c| (&c.path, &c.expect)));
    let mut todo: Vec<&CommentPlan> = comments.iter().filter(|c| ok.contains(&c.path)).collect();
    todo.sort_by(|a, b| (&b.path, b.start).cmp(&(&a.path, a.start)));
    for c in &todo {
        call(
            s,
            "review.commentRange",
            &json!({"anchor": body_pos(&c.path, c.start), "focus": body_pos(&c.path, c.end), "text": c.text, "author": author}),
        )?;
    }
    Ok(json!({"author": author, "comments": todo.len(), "skippedChanged": stale.len()}))
}

/// Selects the cited paragraph (found again by its first words if paragraphs moved).
pub fn go_to_citation(s: &mut Session, citation: &Citation) -> CmdResult {
    let paras = features::paragraphs(&s.doc);
    let path = features::resolve(&paras, citation).ok_or_else(|| CmdError::Params(format!("there is no paragraph {}", citation.paragraph)))?;
    let len = s.doc.para(StoryRef::Body, &path).map_or(0, |p| p.text.len());
    s.sel = wordcraft_engine::Selection {
        anchor: Pos { story: StoryRef::Body, path: path.clone(), off: 0 },
        focus: Pos { story: StoryRef::Body, path, off: len },
    };
    Ok(json!({"anchor": pos_json(&s.sel.anchor), "focus": pos_json(&s.sel.focus)}))
}

// ---------------------------------------------------------------- commands

const MAX_PLANNED: usize = 20_000;

fn author_of(v: &Value) -> Result<String, CmdError> {
    v.get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .ok_or_else(|| CmdError::Params("`author` is required".into()))
}

fn planned<T: for<'de> Deserialize<'de>>(v: &Value, key: &str) -> Result<Vec<T>, CmdError> {
    let items = v.get(key).cloned().ok_or_else(|| CmdError::Params(format!("`{key}` is required")))?;
    let list: Vec<T> = serde_json::from_value(items).map_err(|e| CmdError::Params(format!("`{key}`: {e}")))?;
    if list.len() > MAX_PLANNED {
        return Err(CmdError::Params(format!("`{key}`: at most {MAX_PLANNED}")));
    }
    Ok(list)
}

fn whole(v: &Value) -> Result<bool, CmdError> {
    match v.get("scope").and_then(Value::as_str) {
        None | Some("selection") => Ok(false),
        Some("document") => Ok(true),
        Some(other) => Err(CmdError::Params(format!("`scope` must be \"selection\" or \"document\", not {other:?}"))),
    }
}

fn text_param<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str, CmdError> {
    let text = v
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| CmdError::Params(format!("`{key}` is required")))?;
    if text.chars().count() > max {
        return Err(CmdError::Params(format!("`{key}` is too long (at most {max} characters)")));
    }
    Ok(text)
}

fn providers_cmd(_: &mut Session, _: &Value) -> CmdResult {
    let Some(rt) = runtime() else { return Ok(json!({"providers": [], "default": null, "configured": false})) };
    let list: Vec<Value> = rt
        .settings
        .providers
        .iter()
        .map(|p| json!({"id": p.id, "name": p.name, "kind": p.kind, "model": p.model, "local": p.is_local(), "hasKey": rt.secrets.has(&p.key_id())}))
        .collect();
    let features: BTreeMap<&str, Option<&str>> =
        Feature::ALL.iter().map(|f| (f.key(), rt.settings.provider_for(*f, None).map(|p| p.id.as_str()))).collect();
    Ok(
        json!({"providers": list, "default": rt.settings.default, "features": features, "configured": !rt.settings.providers.is_empty() || rt.fixed.is_some()}),
    )
}

fn rewrite_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let instruction = text_param(v, "instruction", 2000)?.to_string();
    let paras = scope(s, whole(v)?);
    let provider = provider_for(Feature::Edit, v.get("provider").and_then(Value::as_str)).map_err(ai_error)?;
    // The active voice profile shapes rewrites (not proofreading, which changes no style).
    let style = wordcraft_voice::style();
    let plan = plan_rewrite(provider.as_ref(), &paras, &instruction, style.as_deref(), &mut |_| {}, &Cancel::default()).map_err(ai_error)?;
    let mut out = apply_edits(s, provider.name(), &plan.edits)?;
    out["paragraphsChanged"] = json!(plan.changed);
    out["refused"] = json!(plan.refused);
    Ok(out)
}

/// Asks `provider` to sum up a voice profile's learned choices as notes the writer can edit.
/// Blocking. The notes are returned, not saved.
pub fn suggest_voice_notes(provider: &dyn Provider, profile: &wordcraft_voice::Profile, cancel: &Cancel) -> Result<String, AiError> {
    let Some(style) = profile.style() else {
        return Err(AiError::BadReply("this profile has nothing to learn from yet: accept or reject some AI changes first".into()));
    };
    let system = "You describe a writer's voice for an editor. From the material given, write 3 to 8 short plain bullet points \
        (word choice, sentence length, tone, spelling variety, things to avoid). Keep what the writer wrote about themselves. \
        Reply with the bullet points only.";
    let reply = provider.complete(&Request::new(system, style, 1024), &mut |_| {}, cancel)?;
    let notes: String = reply.trim().chars().take(wordcraft_voice::MAX_NOTES).collect();
    if notes.is_empty() {
        return Err(AiError::BadReply("the AI sent no notes".into()));
    }
    Ok(notes)
}

fn voice_notes_cmd(_: &mut Session, v: &Value) -> CmdResult {
    let voices = wordcraft_voice::voices();
    let i = v.get("profile").and_then(Value::as_u64).map_or(voices.active, |i| i as usize);
    let profile = voices.profiles.get(i).ok_or_else(|| CmdError::Params("`profile`: no such profile".into()))?;
    let provider = provider_for(Feature::Voice, v.get("provider").and_then(Value::as_str)).map_err(ai_error)?;
    let notes = suggest_voice_notes(provider.as_ref(), profile, &Cancel::default()).map_err(ai_error)?;
    Ok(json!({"notes": notes, "provider": provider.name()}))
}

/// What an AI clean-up of dictated text asks for: the dictated words only, as dictation leaves
/// them (no punctuation, filler words, mis-heard words).
pub fn dictation_cleanup_instruction(dictated: &str) -> String {
    let dictated: String = dictated.chars().take(4000).collect();
    format!(
        "This paragraph contains text the writer just dictated by voice: «{dictated}». Clean up only that dictated part: \
punctuation, capital letters, obvious mis-heard words, and filler words (um, uh, you know). Keep the writer's words and \
order otherwise, and leave the rest of the paragraph exactly as it is."
    )
}

/// What an AI proofreading pass asks for: mistakes only, never style.
pub const PROOFREAD_INSTRUCTION: &str = "Proofread: fix spelling, grammar, punctuation, capitalization and repeated or missing words only. \
Do not rephrase, restyle, shorten or reorder anything, and leave a paragraph with no mistakes exactly as it is.";

/// `ai.proofread`: [`PROOFREAD_INSTRUCTION`] as tracked changes by the proofreading provider.
fn proofread_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let paras = scope(s, whole(v)?);
    let provider = provider_for(Feature::Proofread, v.get("provider").and_then(Value::as_str)).map_err(ai_error)?;
    let plan = plan_rewrite(provider.as_ref(), &paras, PROOFREAD_INSTRUCTION, None, &mut |_| {}, &Cancel::default()).map_err(ai_error)?;
    let mut out = apply_edits(s, provider.name(), &plan.edits)?;
    out["paragraphsChanged"] = json!(plan.changed);
    out["refused"] = json!(plan.refused);
    Ok(out)
}

fn review_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let paras = scope(s, whole(v).map(|w| w || v.get("scope").is_none())?);
    let provider = provider_for(Feature::Review, v.get("provider").and_then(Value::as_str)).map_err(ai_error)?;
    let plan = plan_review(provider.as_ref(), &paras, None, &mut |_| {}, &Cancel::default()).map_err(ai_error)?;
    apply_comments(s, provider.name(), &plan)
}

fn ask_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let question = text_param(v, "question", 4000)?.to_string();
    let paras = features::paragraphs(&s.doc);
    let provider = provider_for(Feature::Ask, v.get("provider").and_then(Value::as_str)).map_err(ai_error)?;
    let (answer, cites) = ask(provider.as_ref(), &paras, &question, &[], &mut |_| {}, &Cancel::default()).map_err(ai_error)?;
    Ok(json!({"answer": answer, "citations": cites, "provider": provider.name()}))
}

fn apply_edits_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let author = author_of(v)?;
    let edits: Vec<Edit> = planned(v, "edits")?;
    apply_edits(s, &author, &edits)
}

fn apply_comments_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let author = author_of(v)?;
    let comments: Vec<CommentPlan> = planned(v, "comments")?;
    apply_comments(s, &author, &comments)
}

fn goto_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let paragraph = v
        .get("paragraph")
        .and_then(Value::as_u64)
        .filter(|n| *n >= 1)
        .ok_or_else(|| CmdError::Params("`paragraph` must be a number from 1".into()))? as usize;
    let snippet = v.get("snippet").and_then(Value::as_str).unwrap_or("").to_string();
    go_to_citation(s, &Citation { paragraph, snippet })
}

/// The `ai.*` commands. Those that call a provider block until it answers: for the CLI, the MCP
/// server and the control channel. The window plans on a worker thread and applies with
/// `ai.applyEdits` / `ai.applyComments`.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("ai.providers", "AI Providers", "AI", providers_cmd).pure(),
        CommandSpec::new("ai.rewrite", "Rewrite with AI…", "AI › Edit", rewrite_cmd)
            .params(r#"{"instruction": string, "scope"?: "selection" (default; the whole document when nothing is selected) | "document", "provider"?: provider id}"#),
        CommandSpec::new("ai.voiceNotes", "Suggest Voice Notes", "AI › Voice", voice_notes_cmd)
            .pure()
            .params(r#"{"profile"?: index, "provider"?: provider id} (returns notes; voice.update saves them)"#),
        CommandSpec::new("ai.proofread", "Proofread with AI", "AI › Proofread", proofread_cmd)
            .params(r#"{"scope"?: "selection" (default; the whole document when nothing is selected) | "document", "provider"?: provider id}"#),
        CommandSpec::new("ai.review", "Review with AI", "AI › Review", review_cmd)
            .params(r#"{"scope"?: "document" (default) | "selection", "provider"?: provider id}"#),
        CommandSpec::new("ai.ask", "Ask Your Document", "AI › Ask", ask_cmd).pure().params(r#"{"question": string, "provider"?: provider id}"#),
        CommandSpec::new("ai.applyEdits", "Apply AI Edits", "AI", apply_edits_cmd)
            .params(r#"{"author": string, "edits": [{"path": [number], "start": number, "end": number, "text": string, "expect": string (the paragraph's text when planned)}]}"#),
        CommandSpec::new("ai.applyComments", "Add AI Comments", "AI", apply_comments_cmd)
            .params(r#"{"author": string, "comments": [{"path": [number], "start": number, "end": number, "text": string, "expect": string}]}"#),
        CommandSpec::new("ai.goToCitation", "Go to Cited Paragraph", "AI › Ask", goto_cmd).pure().params(r#"{"paragraph": number, "snippet"?: string}"#),
    ]
    .into_iter()
    .chain(chart::specs())
    .collect()
}

/// Whether `v` parses as a position (for callers outside the engine).
pub fn is_position(v: &Value) -> bool {
    parse_pos(v).is_some()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// The runtime is one per process: tests that install one take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn with_mock(replies: Vec<&str>) -> (std::sync::MutexGuard<'static, ()>, Arc<MockProvider>) {
        let guard = TURN.lock().unwrap_or_else(|e| e.into_inner());
        register();
        let mock = Arc::new(MockProvider::new("Claude", replies));
        install(Runtime { settings: AiSettings::default(), secrets: Arc::new(wordcraft_secrets::MemoryStore::new()), fixed: Some(mock.clone()) });
        (guard, mock)
    }

    fn session(text: &str) -> Session {
        let mut s = Session::new(wordcraft_doc::Document::from_text(text));
        s.author = "Robert".into();
        s
    }

    fn changes(s: &mut Session) -> Vec<Value> {
        s.run("review.changes", &json!({})).unwrap().as_array().cloned().unwrap()
    }

    #[test]
    fn a_rewrite_lands_as_word_level_tracked_changes_by_the_provider_in_one_undo_step() {
        let (_turn, mock) = with_mock(vec![r#"[{"paragraph": 1, "text": "The slow brown fox leaps."}]"#]);
        let mut s = session("The quick brown fox jumps.\nUntouched paragraph.");
        let r = s.run("ai.rewrite", &json!({"instruction": "Make it calmer", "scope": "document"})).unwrap();
        assert_eq!(r["author"], "Claude");
        assert_eq!(r["edits"], 2);
        let list = changes(&mut s);
        assert!(list.iter().all(|c| c["author"] == "Claude"), "{list:?}");
        assert!(list.iter().any(|c| c["kind"] == "delete" && c["text"] == "quick"));
        assert!(list.iter().any(|c| c["kind"] == "insert" && c["text"] == "leaps"));
        assert!(!list.iter().any(|c| c["text"].as_str().unwrap_or("").contains("brown")), "unchanged words are not touched");
        assert_eq!(s.author, "Robert");
        let sent = &mock.requests()[0].messages[0].content;
        assert!(sent.contains("[¶1] The quick brown fox jumps.") && sent.contains("Make it calmer"));
        s.run("edit.undo", &json!({})).unwrap();
        assert!(changes(&mut s).is_empty(), "one undo step takes the whole rewrite back");
    }

    #[test]
    fn the_active_voice_goes_with_rewrites_and_learns_what_was_proposed() {
        let (_turn, mock) = with_mock(vec![r#"[{"paragraph": 1, "text": "The slow fox."}]"#, r#"[{"paragraph": 1, "text": "The quick fox."}]"#]);
        let mut voices = wordcraft_voice::Voices::default();
        voices.profiles[0].notes = "Use British spelling.".into();
        wordcraft_voice::install(voices, None);
        let mut s = session("The quick fox.");
        s.run("ai.rewrite", &json!({"instruction": "Calmer", "scope": "document"})).unwrap();
        assert!(mock.requests()[0].system.contains("Use British spelling."));
        s.run("review.rejectByAuthor", &json!({"author": "Claude"})).unwrap();
        let learned = wordcraft_voice::voices().active().clone();
        assert_eq!(learned.rejected, 1, "{:?}", learned.examples);
        assert_eq!((learned.examples[0].before.as_str(), learned.examples[0].proposed.as_str()), ("quick", "slow"));
        // Proofreading changes no style, so the voice isn't sent with it.
        s.run("ai.proofread", &json!({"scope": "document"})).unwrap();
        assert!(!mock.requests()[1].system.contains("British"));
        wordcraft_voice::install(wordcraft_voice::Voices::default(), None);
    }

    #[test]
    fn proofreading_fixes_mistakes_as_tracked_changes_and_asks_for_mistakes_only() {
        let (_turn, mock) = with_mock(vec![r#"[{"paragraph": 1, "text": "This is a test."}]"#]);
        let mut s = session("This is an tset.");
        let r = s.run("ai.proofread", &json!({"scope": "document"})).unwrap();
        assert_eq!(r["author"], "Claude");
        let list = changes(&mut s);
        assert!(list.iter().all(|c| c["author"] == "Claude"), "{list:?}");
        assert!(list.iter().any(|c| c["kind"] == "insert" && c["text"].as_str().unwrap_or("").contains("test")), "{list:?}");
        let sent = &mock.requests()[0].messages[0].content;
        assert!(sent.contains("Proofread") && sent.contains("Do not rephrase"));
    }

    #[test]
    fn an_ai_chart_is_a_tracked_insertion_by_the_provider_that_can_be_rejected() {
        let (_turn, mock) = with_mock(vec![
            r#"{"type": "column", "title": "Sales", "categories": ["Jan", "Feb"], "series": [{"name": "Sales", "values": [10, 12]}]}"#,
        ]);
        let mut s = session("Sales were 10 in Jan and 12 in Feb.");
        let r = s.run("ai.chart", &json!({"request": "sales by month"})).unwrap();
        assert_eq!(r["author"], "Claude");
        assert_eq!(r["unverified"], 0);
        assert!(mock.requests()[0].messages[0].content.contains("Sales were 10 in Jan"));
        let has_chart =
            |s: &Session| {
                s.doc.para_paths(StoryRef::Body).iter().filter_map(|p| s.doc.para(StoryRef::Body, p)).any(|p| {
                    p.objects.iter().any(|o| matches!(o, wordcraft_doc::para::InlineObject::Graphic { graphic, .. } if graphic.chart.is_some()))
                })
            };
        assert!(has_chart(&s));
        let list = changes(&mut s);
        assert!(!list.is_empty() && list.iter().all(|c| c["author"] == "Claude" && c["kind"] == "insert"), "{list:?}");
        assert!(!s.doc.settings.track_changes, "tracking is only forced on for the AI's edit");
        s.run("review.rejectByAuthor", &json!({"author": "Claude"})).unwrap();
        assert!(!has_chart(&s), "rejecting the AI's change removes its chart");
    }

    #[test]
    fn edits_planned_against_old_text_are_skipped_not_misplaced() {
        let (_turn, _mock) = with_mock(vec![]);
        let mut s = session("Original words here.");
        let edit = Edit { path: vec![0], start: 0, end: 8, text: "New".into(), expect: "Something else entirely.".into() };
        let r = s.run("ai.applyEdits", &json!({"author": "Claude", "edits": [edit]})).unwrap();
        assert_eq!(r["edits"], 0);
        assert_eq!(r["skippedChanged"], 1);
        assert!(changes(&mut s).is_empty());
    }

    #[test]
    fn a_review_adds_comments_by_the_provider_on_the_quoted_words() {
        let (_turn, _mock) = with_mock(vec![r#"[{"paragraph": 1, "quote": "grew 10%", "kind": "number", "comment": "Table 2 says 12%."}]"#]);
        let mut s = session("Revenue grew 10% last year.");
        let r = s.run("ai.review", &json!({})).unwrap();
        assert_eq!(r["comments"], 1);
        let comments = s.run("review.comments", &json!({})).unwrap();
        let c = &comments.as_array().unwrap()[0];
        assert_eq!(c["author"], "Claude");
        assert_eq!(c["text"], "Numbers don't match: Table 2 says 12%.");
    }

    #[test]
    fn ask_answers_with_citations_and_go_to_selects_the_paragraph() {
        let (_turn, _mock) = with_mock(vec!["Members pay in March [¶2]."]);
        let mut s = session("Welcome.\nDues are paid every March by all members.\nThanks.");
        let r = s.run("ai.ask", &json!({"question": "When are dues paid?"})).unwrap();
        assert_eq!(r["citations"][0]["paragraph"], 2);
        let snippet = r["citations"][0]["snippet"].as_str().unwrap().to_string();
        s.run("ai.goToCitation", &json!({"paragraph": 2, "snippet": snippet})).unwrap();
        assert_eq!(s.sel.anchor.path.0, vec![1]);
        assert!(s.sel.focus.off > 0);
    }

    #[test]
    fn missing_parameters_are_refused_before_any_request() {
        let (_turn, mock) = with_mock(vec![]);
        let mut s = session("Text.");
        assert!(s.run("ai.rewrite", &json!({})).is_err());
        assert!(s.run("ai.ask", &json!({"question": "  "})).is_err());
        assert!(s.run("ai.applyEdits", &json!({"edits": []})).is_err());
        assert!(mock.requests().is_empty(), "nothing was sent");
    }

    #[test]
    fn saved_settings_hold_no_key() {
        let dir = std::env::temp_dir().join(format!("wordcraft-ai-settings-{}", std::process::id()));
        let file = dir.join("ai.json");
        let store = wordcraft_secrets::MemoryStore::new();
        let mut claude = ProviderConfig::new(Kind::Anthropic, "claude");
        claude.key_env = Some("ANTHROPIC_API_KEY".into());
        store.set(&claude.key_id(), &wordcraft_secrets::Secret::new("sk-ant-secret-value-987654")).unwrap();
        let settings = AiSettings { providers: vec![claude], default: Some("claude".into()), features: BTreeMap::new() };
        settings.save_to(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("sk-ant"), "{text}");
        assert_eq!(AiSettings::load_from(&file).unwrap(), settings);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_choose_a_provider_per_feature_then_the_default() {
        let mut s = AiSettings {
            providers: vec![ProviderConfig::new(Kind::Anthropic, "claude"), ProviderConfig::new(Kind::Ollama, "local")],
            default: Some("claude".into()),
            features: BTreeMap::new(),
        };
        s.features.insert("ask".into(), "local".into());
        assert_eq!(s.provider_for(Feature::Ask, None).unwrap().id, "local");
        assert_eq!(s.provider_for(Feature::Edit, None).unwrap().id, "claude");
        assert_eq!(s.provider_for(Feature::Edit, Some("local")).unwrap().id, "local");
        s.features.insert("edit".into(), "missing".into());
        assert!(s.validate().is_err());
    }

    /// AI tracked changes and AI comments survive a .docx save and reopen with their authors, and
    /// can still be rejected and accepted by author afterwards.
    #[test]
    fn ai_changes_and_comments_round_trip_through_docx_with_their_authors() {
        let (_turn, _mock) = with_mock(vec![
            r#"[{"paragraph": 1, "text": "The slow brown fox."}]"#,
            r#"[{"paragraph": 2, "quote": "costs fell", "kind": "unclear", "comment": "By how much?"}]"#,
        ]);
        let mut s = session("The quick brown fox.\nRevenue rose while costs fell.");
        s.run("ai.rewrite", &json!({"instruction": "Calmer", "scope": "document"})).unwrap();
        s.run("ai.review", &json!({})).unwrap();
        let dir = std::env::temp_dir().join(format!("wordcraft-ai-docx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ai.docx");
        s.run("file.saveAs", &json!({"path": path.to_string_lossy()})).unwrap();

        let mut back = session("");
        back.run("file.open", &json!({"path": path.to_string_lossy()})).unwrap();
        let list = changes(&mut back);
        assert!(!list.is_empty() && list.iter().all(|c| c["author"] == "Claude"), "{list:?}");
        let comments = back.run("review.comments", &json!({})).unwrap();
        let c = &comments.as_array().unwrap()[0];
        assert_eq!(c["author"], "Claude");
        assert!(c["text"].as_str().unwrap().contains("By how much?"));
        back.run("review.rejectByAuthor", &json!({"author": "Claude"})).unwrap();
        assert!(changes(&mut back).is_empty());
        assert!(back.doc.final_text(StoryRef::Body).contains("The quick brown fox."));
        let _ = std::fs::remove_dir_all(dir);
    }
}
