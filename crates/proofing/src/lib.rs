//! Proofing engines for the private build: WordCraft's built-in checker (craft-proof) and
//! [Harper](https://github.com/automattic/harper), each switched on or off.
//!
//! Layout asks [`issues`] for a paragraph's squiggles instead of calling craft-proof directly.
//! Nothing here leaves the computer: Harper's rules and dictionary are compiled in.
//!
//! Until [`install`] runs, the built-in checker is on and Harper off, exactly as upstream
//! behaves, so libraries and upstream's tests see no change. The app installs the saved
//! [`Engines`] (Harper on by default) at start.

use std::cell::RefCell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use harper_core::linting::{LintGroup, LintKind, Linter, Suggestion};
use harper_core::spell::FstDictionary;
use harper_core::{Dialect, Document};
use serde::{Deserialize, Serialize};
use wordcraft_proof::{Issue, IssueKind, ProofLang};

/// Which proofing engines run. Saved as `proofing.json` in the settings folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Engines {
    /// WordCraft's own checker: spelling in every installed language, English grammar rules.
    pub builtin: bool,
    /// Harper: English grammar, style and word-choice rules (spelling too when the built-in
    /// checker is off).
    pub harper: bool,
}

impl Default for Engines {
    fn default() -> Self {
        Engines { builtin: true, harper: true }
    }
}

impl Engines {
    /// `proofing.json` in the settings folder.
    pub fn file() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("proofing.json"))
    }

    /// The saved engines, or the defaults when none are saved or the file can't be read.
    pub fn load() -> Self {
        Self::file().and_then(|f| Self::load_from(&f).ok()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text).map_err(std::io::Error::other)
    }

    /// Save to the settings folder.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::file().ok_or_else(|| std::io::Error::other("no settings folder"))?;
        self.save_to(&path)
    }

    /// Write `path` whole or not at all (a temporary file renamed over it).
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }
}

static BUILTIN: AtomicBool = AtomicBool::new(true);
static HARPER: AtomicBool = AtomicBool::new(false);
pub(crate) static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Switch the engines to `e` (not saved; see [`Engines::save`]). Cached proofing results are
/// dropped through [`generation`].
pub fn install(e: Engines) {
    let old = engines();
    BUILTIN.store(e.builtin, Ordering::Relaxed);
    HARPER.store(e.harper, Ordering::Relaxed);
    if old != e {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// The engines now running.
pub fn engines() -> Engines {
    Engines { builtin: BUILTIN.load(Ordering::Relaxed), harper: HARPER.load(Ordering::Relaxed) }
}

/// Bumped whenever the engines change, so a layout cache keyed on it re-proofs.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// A paragraph's issues from every engine that is on, in order of where they start.
///
/// `text` and `spans` are what craft-proof's `check_text_with` takes; `grammar` is the
/// "check grammar" setting and `list_item` turns off the capital-first-word rule.
pub fn issues(text: &str, spans: &[(Range<usize>, ProofLang)], spelling: &wordcraft_proof::Options, grammar: bool, list_item: bool) -> Vec<Issue> {
    let e = engines();
    let mut out = if e.builtin { wordcraft_proof::check_text_with(text, spans, spelling, grammar, list_item) } else { Vec::new() };
    if e.harper {
        let extra = harper_issues(text, spans, grammar, !e.builtin, list_item);
        if !extra.is_empty() {
            // Where both engines flag the same words, the built-in checker's issue stays: it
            // knows the user dictionary and the document's languages.
            let kept: Vec<Issue> = extra.into_iter().filter(|h| !out.iter().any(|b| b.start < h.end && h.start < b.end)).collect();
            out.extend(kept);
            out.sort_by_key(|i| (i.start, i.end));
        }
    }
    // House-style rules (a brand kit's): always shown, beside whatever the engines found.
    let ruled = rules::issues(text, spans);
    if !ruled.is_empty() {
        out.extend(ruled.into_iter().filter(|r| !out.iter().any(|o| o.start == r.start && o.end == r.end)).collect::<Vec<_>>());
        out.sort_by_key(|i| (i.start, i.end));
    }
    out
}

pub mod rules;

/// Harper's dictionary, loaded once (it is compiled in).
fn dictionary() -> Arc<FstDictionary> {
    static DICT: OnceLock<Arc<FstDictionary>> = OnceLock::new();
    DICT.get_or_init(FstDictionary::curated).clone()
}

thread_local! {
    /// Harper's rules for the last dialect this thread checked: building them takes a moment, and
    /// layout proofs paragraphs on several threads.
    static LINTER: RefCell<Option<(Dialect, LintGroup)>> = const { RefCell::new(None) };
}

fn dialect(lang: ProofLang) -> Dialect {
    match lang {
        ProofLang::EnGb => Dialect::British,
        ProofLang::EnAu => Dialect::Australian,
        ProofLang::EnCa => Dialect::Canadian,
        _ => Dialect::American,
    }
}

/// Harper's issues in the English parts of `text`. Spelling only with `spelling` (the built-in
/// checker off), grammar and style only with `grammar`.
pub fn harper_issues(text: &str, spans: &[(Range<usize>, ProofLang)], grammar: bool, spelling: bool, list_item: bool) -> Vec<Issue> {
    if !grammar && !spelling {
        return Vec::new();
    }
    // Text with no language runs is English, as craft-proof takes it.
    let english: Vec<(Range<usize>, ProofLang)> =
        if spans.is_empty() { vec![(0..text.len(), ProofLang::default())] } else { spans.iter().filter(|(_, l)| l.is_english()).cloned().collect() };
    let Some((_, first)) = english.first() else { return Vec::new() };
    if text.trim().is_empty() || text.len() > 100_000 {
        return Vec::new();
    }
    let dialect = dialect(*first);
    let chars: Vec<char> = text.chars().collect();
    // Byte offset of each character, and of the end.
    let mut byte_at: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    byte_at.push(text.len());
    let lints = LINTER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_none_or(|(d, _)| *d != dialect) {
            *slot = Some((dialect, LintGroup::new_curated(dictionary(), dialect)));
        }
        let (_, linter) = slot.as_mut().expect("just set");
        linter.lint(&Document::new_plain_english_curated_chars(&chars))
    });
    let user_words: Vec<String> = if spelling { wordcraft_proof::user_dictionary() } else { Vec::new() };
    let mut out = Vec::new();
    for lint in lints {
        let (Some(&start), Some(&end)) = (byte_at.get(lint.span.start), byte_at.get(lint.span.end)) else { continue };
        if start >= end || !english.iter().any(|(r, _)| r.start <= start && end <= r.end) {
            continue;
        }
        let words = &text[start..end];
        // Inline objects and tracked deletions are U+0001 in proofing text: never flag them.
        if words.contains('\u{1}') {
            continue;
        }
        let kind = if lint.lint_kind == LintKind::Spelling { IssueKind::Spelling } else { IssueKind::Grammar };
        match kind {
            IssueKind::Spelling if !spelling || user_words.iter().any(|w| w.eq_ignore_ascii_case(words)) => continue,
            IssueKind::Grammar if !grammar => continue,
            // A list item may start in lower case.
            IssueKind::Grammar if list_item && lint.lint_kind == LintKind::Capitalization && start == first_word(text) => continue,
            _ => {}
        }
        let suggestions = lint
            .suggestions
            .iter()
            .filter_map(|s| match s {
                Suggestion::ReplaceWith(c) => Some(c.iter().collect::<String>()),
                Suggestion::InsertAfter(c) => Some(format!("{words}{}", c.iter().collect::<String>())),
                Suggestion::Remove => None,
            })
            .filter(|s| s != words)
            .take(5)
            .collect();
        out.push(Issue { start, end, kind, message: lint.message, suggestions, lang: *first });
    }
    out.sort_by_key(|i| (i.start, i.end));
    out.dedup_by(|a, b| a.start < b.end && b.start < a.end);
    out
}

/// Byte offset of the first letter or digit in `text`.
fn first_word(text: &str) -> usize {
    text.char_indices().find(|(_, c)| c.is_alphanumeric()).map_or(0, |(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn en(text: &str) -> Vec<(Range<usize>, ProofLang)> {
        vec![(0..text.len(), ProofLang::En)]
    }

    #[test]
    fn harper_finds_a_grammar_mistake_with_a_fix() {
        let text = "This is an test of the checker.";
        let found = harper_issues(text, &en(text), true, false, false);
        let issue = found.iter().find(|i| &text[i.start..i.end] == "an").expect("an → a");
        assert_eq!(issue.kind, IssueKind::Grammar);
        assert!(issue.suggestions.iter().any(|s| s == "a"), "{:?}", issue.suggestions);
    }

    #[test]
    fn harper_spelling_only_when_asked_and_not_for_user_words() {
        let text = "The qwzxv was late.";
        assert!(harper_issues(text, &en(text), true, false, false).iter().all(|i| i.kind != IssueKind::Spelling));
        assert!(harper_issues(text, &en(text), false, true, false).iter().any(|i| i.kind == IssueKind::Spelling));
    }

    #[test]
    fn harper_skips_other_languages_and_objects() {
        let text = "This is an test.";
        assert!(harper_issues(text, &[(0..text.len(), ProofLang::from_tag(Some("de-DE")))], true, true, false).is_empty());
        let text = "This is \u{1} an test.";
        let found = harper_issues(text, &en(text), true, false, false);
        assert!(found.iter().all(|i| !text[i.start..i.end].contains('\u{1}')));
    }

    #[test]
    fn byte_offsets_after_multibyte_text() {
        let text = "Café — this is an test.";
        let found = harper_issues(text, &en(text), true, false, false);
        assert!(found.iter().any(|i| &text[i.start..i.end] == "an"), "{found:?}");
    }

    #[test]
    fn engines_round_trip_and_switch() {
        let dir = std::env::temp_dir().join(format!("wc-proofing-{}", std::process::id()));
        let path = dir.join("proofing.json");
        let e = Engines { builtin: false, harper: true };
        e.save_to(&path).unwrap();
        assert_eq!(Engines::load_from(&path).unwrap(), e);
        let _ = std::fs::remove_dir_all(&dir);

        let g = generation();
        install(Engines { builtin: true, harper: false });
        install(Engines { builtin: true, harper: true });
        assert!(generation() > g);
        let text = "This is an test.";
        let both = issues(text, &en(text), &Default::default(), true, false);
        assert!(both.iter().any(|i| &text[i.start..i.end] == "an"));
        install(Engines { builtin: true, harper: false });
    }
}
