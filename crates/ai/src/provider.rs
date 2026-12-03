//! Talking to a model: provider settings, the request, streaming replies, errors.
//!
//! Two wire formats cover every provider this build supports:
//! - Anthropic's Messages API (Claude), streamed as server-sent events.
//! - The OpenAI chat-completions format, which OpenAI (ChatGPT), xAI (Grok), Ollama and most
//!   self-hosted bots speak. A custom provider is this format at any address.
//!
//! A provider is only ever called from a worker thread or a headless command, never from the
//! window's frame. Nothing here logs a prompt, a reply or a key; errors pass through
//! [`wordcraft_secrets::redact`] before anyone sees them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordcraft_secrets::{Secret, SecretError, SecretStore};

/// The largest reply read from a provider, in bytes. A longer one is cut off and refused.
pub const MAX_REPLY: u64 = 2 * 1024 * 1024;

/// Which wire format and defaults a provider uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Anthropic,
    OpenAi,
    Xai,
    Ollama,
    Custom,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Anthropic, Kind::OpenAi, Kind::Xai, Kind::Ollama, Kind::Custom];

    /// What the settings list calls it.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Anthropic => "Claude (Anthropic)",
            Kind::OpenAi => "ChatGPT (OpenAI)",
            Kind::Xai => "Grok (xAI)",
            Kind::Ollama => "Ollama (on this computer)",
            Kind::Custom => "Custom (OpenAI-compatible)",
        }
    }

    /// The name its tracked changes and comments carry unless you choose another.
    pub fn default_name(self) -> &'static str {
        match self {
            Kind::Anthropic => "Claude",
            Kind::OpenAi => "ChatGPT",
            Kind::Xai => "Grok",
            Kind::Ollama => "Ollama",
            Kind::Custom => "AI",
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Kind::Anthropic => "https://api.anthropic.com",
            Kind::OpenAi => "https://api.openai.com/v1",
            Kind::Xai => "https://api.x.ai/v1",
            Kind::Ollama => "http://localhost:11434/v1",
            Kind::Custom => "",
        }
    }

    /// A model to start from; every one can be changed in Settings.
    pub fn default_model(self) -> &'static str {
        match self {
            Kind::Anthropic => "claude-sonnet-5-5",
            Kind::OpenAi => "gpt-5",
            Kind::Xai => "grok-4",
            Kind::Ollama => "llama3.2",
            Kind::Custom => "",
        }
    }

    /// Whether a request without a key can't work. Ollama needs none; a custom endpoint may.
    pub fn needs_key(self) -> bool {
        matches!(self, Kind::Anthropic | Kind::OpenAi | Kind::Xai)
    }

    fn anthropic_format(self) -> bool {
        self == Kind::Anthropic
    }
}

/// One configured provider, as stored in `ai.json`. There is no key field: the key lives in the
/// keychain under [`ProviderConfig::key_id`], or in the environment variable `key_env` names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    /// Short and stable: letters, digits, `-` and `_`. Names the keychain entry.
    pub id: String,
    /// The author name on its tracked changes and comments ("Claude", "Grok", "My Grok bot").
    pub name: String,
    pub kind: Kind,
    pub base_url: String,
    pub model: String,
    /// An environment variable to read the key from when the keychain has none (servers, CI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    /// Extra request headers your endpoint needs. Never a key: those go in the keychain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

impl ProviderConfig {
    /// A provider of `kind` with its defaults, under `id`.
    pub fn new(kind: Kind, id: impl Into<String>) -> Self {
        ProviderConfig {
            id: id.into(),
            name: kind.default_name().into(),
            kind,
            base_url: kind.default_base_url().into(),
            model: kind.default_model().into(),
            key_env: None,
            headers: Vec::new(),
            max_tokens: None,
        }
    }

    /// The keychain entry its key is stored under.
    pub fn key_id(&self) -> String {
        format!("ai.provider.{}", self.id)
    }

    /// Whether it talks to this computer only (no key, no data leaves the machine).
    pub fn is_local(&self) -> bool {
        let authority = self.base_url.trim().split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
        let host = match authority.strip_prefix('[') {
            // An IPv6 literal: `[::1]:11434`.
            Some(rest) => rest.split(']').next().unwrap_or(""),
            None => authority.split(':').next().unwrap_or(""),
        };
        matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1")
    }

    /// What's wrong with it, if anything, in words for the settings page.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() || self.id.len() > 40 || !self.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("the id must be 1–40 letters, digits, - or _".into());
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
            return Err("the name must be 1–60 plain characters".into());
        }
        let url = self.base_url.trim();
        let https = url.starts_with("https://");
        if !(https || (url.starts_with("http://") && (self.is_local() || self.kind == Kind::Custom))) {
            return Err("the address must start with https:// (http:// only for this computer or a custom endpoint)".into());
        }
        if self.model.trim().is_empty() {
            return Err("choose a model".into());
        }
        for (header, value) in &self.headers {
            let lower = header.to_ascii_lowercase();
            if matches!(lower.as_str(), "authorization" | "x-api-key" | "api-key") {
                return Err(format!("put the key in the key field, not the {header} header: keys are kept in the keychain"));
            }
            if header.is_empty() || !header.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') || value.chars().any(char::is_control)
            {
                return Err(format!("the header {header:?} isn't valid"));
            }
        }
        if let Some(var) = &self.key_env
            && (var.is_empty() || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            return Err("the key variable must be a plain environment variable name".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

/// One request: a system prompt and the conversation so far.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub system: String,
    pub messages: Vec<Message>,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
}

impl Request {
    pub fn new(system: impl Into<String>, user: impl Into<String>, max_tokens: u32) -> Self {
        Request { system: system.into(), messages: vec![Message { role: Role::User, content: user.into() }], max_tokens, temperature: Some(0.2) }
    }
}

/// Stops a request in flight: checked between streamed pieces.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Why a request didn't produce a usable reply. Every message is safe to show and to log: keys
/// are redacted and no document text is included.
#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum AiError {
    #[error("AI isn't set up: {0}")]
    NotConfigured(String),
    #[error("{0} needs an API key: add one in Review › AI › AI Settings")]
    NoKey(String),
    #[error("couldn't reach {provider}: {message}")]
    Network { provider: String, message: String },
    #[error("{provider} answered {status}: {message}")]
    Http { provider: String, status: u16, message: String },
    #[error("cancelled")]
    Cancelled,
    #[error("the reply couldn't be used: {0}")]
    BadReply(String),
    #[error("AI isn't available here: {0}")]
    Unavailable(String),
    #[error("the keychain refused: {0}")]
    Keychain(String),
}

/// A model to send requests to.
pub trait Provider: Send + Sync {
    /// The author name for its tracked changes and comments.
    fn name(&self) -> &str;
    /// Whether nothing leaves this computer.
    fn is_local(&self) -> bool {
        false
    }
    /// Sends `request`, calls `on_text` with each piece of the reply as it streams in, and
    /// returns the whole reply.
    fn complete(&self, request: &Request, on_text: &mut dyn FnMut(&str), cancel: &Cancel) -> Result<String, AiError>;
}

/// The provider `config` describes, with its key from `secrets` (or the environment variable it
/// names). Refuses when a needed key is missing.
pub fn connect(config: &ProviderConfig, secrets: &dyn SecretStore) -> Result<Arc<dyn Provider>, AiError> {
    config.validate().map_err(AiError::NotConfigured)?;
    let stored = match secrets.get(&config.key_id()) {
        Ok(key) => key,
        // No keychain (a headless server): the environment variable may still have it.
        Err(SecretError::Unavailable(_)) => None,
        Err(e) => return Err(AiError::Keychain(e.to_string())),
    };
    let key = stored
        .filter(|k| !k.is_empty())
        .or_else(|| config.key_env.as_ref().and_then(|var| std::env::var(var).ok()).filter(|v| !v.trim().is_empty()).map(Secret::new));
    if config.kind.needs_key() && key.is_none() {
        return Err(AiError::NoKey(config.name.clone()));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Ok(Arc::new(http::Http::new(config.clone(), key)))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = key;
        Err(AiError::Unavailable("the web build has no AI features".into()))
    }
}

// ---------------------------------------------------------------- server-sent events

/// One server-sent event: its `event:` name (may be empty) and its `data:` lines joined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

/// Reads a server-sent-event stream a line at a time.
#[derive(Default)]
pub struct Sse {
    event: String,
    data: String,
}

impl Sse {
    /// Takes one line (without its newline); returns an event when a blank line ends one.
    pub fn line(&mut self, line: &str) -> Option<SseEvent> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if self.event.is_empty() && self.data.is_empty() {
                return None;
            }
            return Some(SseEvent { event: std::mem::take(&mut self.event), data: std::mem::take(&mut self.data) });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            _ => {}
        }
        None
    }
}

/// What one streamed event means.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Done,
    Error(String),
    Nothing,
}

/// Reads one event in Anthropic's format.
pub fn anthropic_piece(ev: &SseEvent) -> Piece {
    let Ok(v) = serde_json::from_str::<Value>(&ev.data) else { return Piece::Nothing };
    match v.get("type").and_then(Value::as_str).unwrap_or(ev.event.as_str()) {
        "content_block_delta" => v.pointer("/delta/text").and_then(Value::as_str).map_or(Piece::Nothing, |t| Piece::Text(t.into())),
        "message_stop" => Piece::Done,
        "error" => Piece::Error(v.pointer("/error/message").and_then(Value::as_str).unwrap_or("the provider reported an error").into()),
        _ => Piece::Nothing,
    }
}

/// Reads one event in the OpenAI chat-completions format.
pub fn openai_piece(ev: &SseEvent) -> Piece {
    if ev.data.trim() == "[DONE]" {
        return Piece::Done;
    }
    let Ok(v) = serde_json::from_str::<Value>(&ev.data) else { return Piece::Nothing };
    if let Some(message) = v.pointer("/error/message").and_then(Value::as_str) {
        return Piece::Error(message.into());
    }
    v.pointer("/choices/0/delta/content").and_then(Value::as_str).map_or(Piece::Nothing, |t| Piece::Text(t.into()))
}

/// The text of a whole (not streamed) reply, for an endpoint that ignores `stream: true`.
pub fn whole_reply_text(body: &Value, anthropic: bool) -> Option<String> {
    if anthropic {
        let parts = body.get("content")?.as_array()?;
        Some(parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect())
    } else {
        body.pointer("/choices/0/message/content").and_then(Value::as_str).map(str::to_string)
    }
}

/// The request body in each format.
pub fn request_body(request: &Request, model: &str, anthropic: bool, max_tokens: u32) -> Value {
    let messages: Vec<Value> = request.messages.iter().map(|m| serde_json::json!({"role": m.role, "content": m.content})).collect();
    let mut body = if anthropic {
        serde_json::json!({"model": model, "max_tokens": max_tokens, "system": request.system, "messages": messages, "stream": true})
    } else {
        let mut all = vec![serde_json::json!({"role": "system", "content": request.system})];
        all.extend(messages);
        serde_json::json!({"model": model, "max_tokens": max_tokens, "messages": all, "stream": true})
    };
    if let Some(t) = request.temperature {
        body["temperature"] = serde_json::json!(t);
    }
    body
}

/// The message inside an error reply's JSON (`{"error": {"message": …}}`), else the start of the
/// body, so a server's own words reach the user (after redaction).
pub fn error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.pointer("/error/message").or_else(|| v.get("error")).or_else(|| v.get("message")).and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| body.chars().take(300).collect())
}

#[cfg(not(target_arch = "wasm32"))]
mod http {
    use std::io::{BufRead, BufReader, Read};
    use std::time::Duration;

    use wordcraft_secrets::{Secret, redact};

    use super::{
        AiError, Cancel, MAX_REPLY, Piece, Provider, ProviderConfig, Request, Sse, anthropic_piece, openai_piece, request_body, whole_reply_text,
    };

    pub(super) struct Http {
        config: ProviderConfig,
        key: Option<Secret>,
        agent: ureq::Agent,
    }

    impl Http {
        pub(super) fn new(config: ProviderConfig, key: Option<Secret>) -> Self {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_recv_response(Some(Duration::from_secs(180)))
                .timeout_recv_body(Some(Duration::from_secs(600)))
                .http_status_as_error(false)
                .build()
                .into();
            Http { config, key, agent }
        }

        fn redacted(&self, text: &str) -> String {
            let keys: Vec<&Secret> = self.key.iter().collect();
            redact(text, &keys)
        }

        fn url(&self) -> String {
            let base = self.config.base_url.trim().trim_end_matches('/');
            if self.config.kind.anthropic_format() { format!("{base}/v1/messages") } else { format!("{base}/chat/completions") }
        }
    }

    impl Provider for Http {
        fn name(&self) -> &str {
            &self.config.name
        }

        fn is_local(&self) -> bool {
            self.config.is_local()
        }

        fn complete(&self, request: &Request, on_text: &mut dyn FnMut(&str), cancel: &Cancel) -> Result<String, AiError> {
            let anthropic = self.config.kind.anthropic_format();
            let max_tokens = self.config.max_tokens.unwrap_or(request.max_tokens);
            let body = request_body(request, &self.config.model, anthropic, max_tokens);
            let provider = self.config.name.clone();
            let mut builder = self.agent.post(self.url()).header("content-type", "application/json").header("accept", "text/event-stream");
            if anthropic {
                builder = builder.header("anthropic-version", "2023-06-01");
                if let Some(key) = &self.key {
                    builder = builder.header("x-api-key", key.expose());
                }
            } else if let Some(key) = &self.key {
                builder = builder.header("authorization", format!("Bearer {}", key.expose()));
            }
            for (name, value) in &self.config.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response = builder
                .send(body.to_string())
                .map_err(|e| AiError::Network { provider: provider.clone(), message: self.redacted(&e.to_string()) })?;
            let status = response.status().as_u16();
            let streamed = response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|c| c.contains("event-stream"));
            let mut reader = response.into_body().into_reader().take(MAX_REPLY);
            if status >= 400 {
                let mut text = String::new();
                let _ = (&mut reader).take(64 * 1024).read_to_string(&mut text);
                return Err(AiError::Http { provider, status, message: self.redacted(&super::error_message(&text)) });
            }
            if !streamed {
                let mut text = String::new();
                reader
                    .read_to_string(&mut text)
                    .map_err(|e| AiError::Network { provider: provider.clone(), message: self.redacted(&e.to_string()) })?;
                let value: serde_json::Value =
                    serde_json::from_str(&text).map_err(|_| AiError::BadReply(format!("{provider} sent something that isn't JSON")))?;
                let out = whole_reply_text(&value, anthropic).ok_or_else(|| AiError::BadReply(format!("{provider}'s reply had no text")))?;
                on_text(&out);
                return Ok(out);
            }
            let mut sse = Sse::default();
            let mut out = String::new();
            for line in BufReader::new(reader).lines() {
                if cancel.is_cancelled() {
                    return Err(AiError::Cancelled);
                }
                let line = line.map_err(|e| AiError::Network { provider: provider.clone(), message: self.redacted(&e.to_string()) })?;
                let Some(event) = sse.line(&line) else { continue };
                match if anthropic { anthropic_piece(&event) } else { openai_piece(&event) } {
                    Piece::Text(t) => {
                        on_text(&t);
                        out.push_str(&t);
                    }
                    Piece::Done => break,
                    Piece::Error(message) => return Err(AiError::Http { provider, status, message: self.redacted(&message) }),
                    Piece::Nothing => {}
                }
            }
            if out.len() as u64 >= MAX_REPLY {
                return Err(AiError::BadReply("the reply was too long".into()));
            }
            Ok(out)
        }
    }
}

/// A provider that answers from a script, for tests and demos. It never touches the network.
pub struct MockProvider {
    name: String,
    replies: Mutex<VecDeque<Result<String, AiError>>>,
    requests: Mutex<Vec<Request>>,
}

impl MockProvider {
    pub fn new(name: impl Into<String>, replies: Vec<&str>) -> Self {
        MockProvider {
            name: name.into(),
            replies: Mutex::new(replies.into_iter().map(|r| Ok(r.to_string())).collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Makes the next request fail with `error`.
    pub fn fail_next(&self, error: AiError) {
        if let Ok(mut r) = self.replies.lock() {
            r.push_front(Err(error));
        }
    }

    /// The requests it was sent, in order.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }
}

impl Provider for MockProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_local(&self) -> bool {
        true
    }

    fn complete(&self, request: &Request, on_text: &mut dyn FnMut(&str), cancel: &Cancel) -> Result<String, AiError> {
        if let Ok(mut seen) = self.requests.lock() {
            seen.push(request.clone());
        }
        if cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        let next = self.replies.lock().ok().and_then(|mut r| r.pop_front());
        let reply = next.unwrap_or_else(|| Err(AiError::BadReply("the test provider has no reply left".into())))?;
        // Streams in a few pieces, as a real provider would.
        let mut cut = 0;
        for (i, _) in reply.char_indices().filter(|(i, _)| *i > 0 && i % 40 == 0) {
            on_text(&reply[cut..i]);
            cut = i;
        }
        on_text(&reply[cut..]);
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_reads_events_split_over_lines() {
        let mut sse = Sse::default();
        let mut got = Vec::new();
        for line in [
            "event: content_block_delta",
            "data: {\"type\":\"content_block_delta\",",
            "data: \"delta\":{\"text\":\"Hi\"}}",
            "",
            ": ping",
            "data: [DONE]",
            "",
        ] {
            got.extend(sse.line(line));
        }
        assert_eq!(got.len(), 2);
        assert_eq!(anthropic_piece(&got[0]), Piece::Text("Hi".into()));
        assert_eq!(openai_piece(&got[1]), Piece::Done);
    }

    #[test]
    fn openai_pieces_and_errors_are_read() {
        let text = SseEvent { event: String::new(), data: r#"{"choices":[{"delta":{"content":"Hello"}}]}"#.into() };
        assert_eq!(openai_piece(&text), Piece::Text("Hello".into()));
        let err = SseEvent { event: String::new(), data: r#"{"error":{"message":"rate limited"}}"#.into() };
        assert_eq!(openai_piece(&err), Piece::Error("rate limited".into()));
    }

    #[test]
    fn request_bodies_put_the_system_prompt_where_each_format_wants_it() {
        let r = Request::new("Be brief.", "Hi", 100);
        let a = request_body(&r, "m", true, 100);
        assert_eq!(a["system"], "Be brief.");
        assert_eq!(a["messages"][0]["role"], "user");
        let o = request_body(&r, "m", false, 100);
        assert_eq!(o["messages"][0]["role"], "system");
        assert_eq!(o["messages"][1]["content"], "Hi");
        assert_eq!(o["stream"], true);
    }

    #[test]
    fn validation_keeps_keys_out_of_headers_and_plain_http_to_local_or_custom() {
        let mut c = ProviderConfig::new(Kind::OpenAi, "openai");
        assert!(c.validate().is_ok());
        c.headers.push(("Authorization".into(), "Bearer x".into()));
        assert!(c.validate().unwrap_err().contains("keychain"));
        let mut c = ProviderConfig::new(Kind::OpenAi, "openai");
        c.base_url = "http://api.example.com/v1".into();
        assert!(c.validate().is_err(), "plain http to a remote host");
        let ollama = ProviderConfig::new(Kind::Ollama, "local");
        assert!(ollama.validate().is_ok() && ollama.is_local());
        let mut bot = ProviderConfig::new(Kind::Custom, "grokbot");
        bot.base_url = "http://192.168.1.20:8080/v1".into();
        bot.model = "grok-bot".into();
        assert!(bot.validate().is_ok(), "a custom endpoint may be plain http on a home network");
    }

    #[test]
    fn connect_refuses_a_missing_key_and_takes_one_from_the_store() {
        let store = wordcraft_secrets::MemoryStore::new();
        let c = ProviderConfig::new(Kind::Anthropic, "claude");
        assert!(matches!(connect(&c, &store), Err(AiError::NoKey(_))));
        store.set(&c.key_id(), &Secret::new("sk-ant-test-key-123456")).unwrap();
        let p = connect(&c, &store).unwrap();
        assert_eq!(p.name(), "Claude");
        let ollama = ProviderConfig::new(Kind::Ollama, "local");
        assert!(connect(&ollama, &store).is_ok(), "Ollama needs no key");
    }

    #[test]
    fn the_mock_streams_its_reply_and_records_requests() {
        let reply = "x".repeat(100);
        let mock = MockProvider::new("Claude", vec![reply.as_str()]);
        let mut pieces = 0;
        let out = mock.complete(&Request::new("s", "u", 10), &mut |_| pieces += 1, &Cancel::default()).unwrap();
        assert_eq!(out.len(), 100);
        assert!(pieces > 1, "streamed in pieces");
        assert_eq!(mock.requests().len(), 1);
    }
}
