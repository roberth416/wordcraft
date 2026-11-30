//! API keys for the AI providers and data sources, kept in the operating system's keychain.
//!
//! The rule this crate exists for: a key is never written to a document, a log or a settings file.
//! Settings name a key by its id (`ai.provider.<id>`); the key itself lives only in the keychain,
//! under the service [`SERVICE`]. A key read back is a [`Secret`], which cannot be printed
//! (`Debug` shows `Secret(…)`) and is wiped from memory when dropped. [`redact`] removes known
//! keys from any text before it is shown or logged.
//!
//! The web build has no keychain: [`Keychain`] there stores nothing and says so, and the features
//! that need a key are hidden.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::HashMap;
use std::sync::Mutex;

use zeroize::Zeroize;

/// The keychain service every entry is filed under.
pub const SERVICE: &str = "WordCraft (private build)";

/// Why a key could not be read, stored or removed.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// There is no keychain here: the web build, or a Linux machine without a Secret Service.
    #[error("no keychain is available on this computer: {0}")]
    Unavailable(String),
    /// The keychain refused (locked, denied, or another error it reported).
    #[error("the keychain refused: {0}")]
    Keychain(String),
    /// An id that is empty or too long to be a keychain account name.
    #[error("not a key id: {0:?}")]
    BadId(String),
}

/// A key as read from the keychain. It never prints, and its memory is cleared when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    /// The key itself, for the one place that sends it (an `Authorization` header).
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Where keys are kept. [`Keychain`] in the app; [`MemoryStore`] in tests.
pub trait SecretStore: Send + Sync {
    /// The key stored under `id`, or `None` when there is none.
    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError>;
    /// Stores `value` under `id`, replacing any key there.
    fn set(&self, id: &str, value: &Secret) -> Result<(), SecretError>;
    /// Removes the key under `id`. Already gone is success.
    fn delete(&self, id: &str) -> Result<(), SecretError>;
    /// Whether a key is stored under `id`, without handing it out.
    fn has(&self, id: &str) -> bool {
        matches!(self.get(id), Ok(Some(_)))
    }
}

fn check_id(id: &str) -> Result<(), SecretError> {
    if id.trim().is_empty() || id.len() > 200 || id.chars().any(char::is_control) {
        return Err(SecretError::BadId(id.chars().take(40).collect()));
    }
    Ok(())
}

/// The operating system's keychain.
#[derive(Clone, Copy, Debug, Default)]
pub struct Keychain;

#[cfg(not(target_arch = "wasm32"))]
impl Keychain {
    fn entry(id: &str) -> Result<keyring_core::Entry, SecretError> {
        check_id(id)?;
        // Installs the platform store on the first call, once per process.
        if let Err(e) = keyring::Entry::store_status() {
            return Err(SecretError::Unavailable(e.to_string()));
        }
        #[cfg(target_os = "windows")]
        {
            // A key entered on this machine stays on it: not part of a roaming profile.
            let modifiers = HashMap::from([("persistence", "Local")]);
            keyring_core::Entry::new_with_modifiers(SERVICE, id, &modifiers).map_err(|e| SecretError::Keychain(e.to_string()))
        }
        #[cfg(not(target_os = "windows"))]
        keyring_core::Entry::new(SERVICE, id).map_err(|e| SecretError::Keychain(e.to_string()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl SecretStore for Keychain {
    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError> {
        match Keychain::entry(id)?.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }

    fn set(&self, id: &str, value: &Secret) -> Result<(), SecretError> {
        Keychain::entry(id)?.set_password(value.expose()).map_err(|e| SecretError::Keychain(e.to_string()))
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        match Keychain::entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl SecretStore for Keychain {
    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError> {
        check_id(id)?;
        Ok(None)
    }

    fn set(&self, _id: &str, _value: &Secret) -> Result<(), SecretError> {
        Err(SecretError::Unavailable("the web build keeps no keys".into()))
    }

    fn delete(&self, _id: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

/// A keychain stand-in that keeps keys in memory, for tests and for keys given on a command line.
#[derive(Default)]
pub struct MemoryStore {
    keys: Mutex<HashMap<String, Secret>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError> {
        check_id(id)?;
        let keys = self.keys.lock().map_err(|_| SecretError::Keychain("memory store poisoned".into()))?;
        Ok(keys.get(id).cloned())
    }

    fn set(&self, id: &str, value: &Secret) -> Result<(), SecretError> {
        check_id(id)?;
        let mut keys = self.keys.lock().map_err(|_| SecretError::Keychain("memory store poisoned".into()))?;
        keys.insert(id.to_string(), value.clone());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        check_id(id)?;
        let mut keys = self.keys.lock().map_err(|_| SecretError::Keychain("memory store poisoned".into()))?;
        keys.remove(id);
        Ok(())
    }
}

/// `text` with every non-empty secret in `secrets` replaced by `[redacted]`, and anything shaped
/// like a bearer token or an `sk-…`/`xai-…` key replaced too, for error messages a server echoed
/// back with the key in them.
pub fn redact(text: &str, secrets: &[&Secret]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        let value = secret.expose().trim();
        // A very short "key" would redact ordinary words; real keys are long.
        if value.len() >= 8 {
            out = out.replace(value, "[redacted]");
        }
    }
    redact_key_shapes(&out)
}

/// Replaces words that look like API keys (`sk-…`, `xai-…`, `sk-ant-…`, `Bearer …`) with
/// `[redacted]`, whatever store they came from.
fn redact_key_shapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut redact_next = false;
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let bare = word.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '(' | '}' | '{'));
        let keyish = (bare.starts_with("sk-") || bare.starts_with("xai-") || bare.starts_with("gsk_")) && bare.len() >= 16;
        if redact_next || keyish {
            out.push_str(&word.replace(bare, "[redacted]"));
        } else {
            out.push_str(word);
        }
        redact_next = bare.eq_ignore_ascii_case("bearer");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_prints() {
        let s = Secret::new("sk-ant-very-secret-value-123");
        assert_eq!(format!("{s:?}"), "Secret(…)");
        assert!(!format!("{:?}", Some(&s)).contains("very-secret"));
    }

    #[test]
    fn memory_store_keeps_replaces_and_forgets() {
        let store = MemoryStore::new();
        assert!(!store.has("ai.provider.claude"));
        store.set("ai.provider.claude", &Secret::new("one")).unwrap();
        store.set("ai.provider.claude", &Secret::new("two")).unwrap();
        assert_eq!(store.get("ai.provider.claude").unwrap().unwrap().expose(), "two");
        store.delete("ai.provider.claude").unwrap();
        store.delete("ai.provider.claude").unwrap();
        assert!(store.get("ai.provider.claude").unwrap().is_none());
        assert!(matches!(store.get(""), Err(SecretError::BadId(_))));
    }

    #[test]
    fn redact_removes_known_keys_and_key_shaped_words() {
        let key = Secret::new("my-custom-bot-key-0042");
        let text =
            "401 from server: key my-custom-bot-key-0042 invalid; header Bearer abcdefghijkl; also sk-proj-ABCDEFGHIJKLMNOP and xai-1234567890abcdef";
        let out = redact(text, &[&key]);
        for leaked in ["my-custom-bot-key-0042", "abcdefghijkl", "sk-proj-ABCDEFGHIJKLMNOP", "xai-1234567890abcdef"] {
            assert!(!out.contains(leaked), "{leaked} leaked: {out}");
        }
        assert!(out.contains("401 from server"), "the rest of the message stays: {out}");
    }

    #[test]
    fn a_short_key_does_not_redact_ordinary_words() {
        let out = redact("the model is busy", &[&Secret::new("is")]);
        assert_eq!(out, "the model is busy");
    }
}
