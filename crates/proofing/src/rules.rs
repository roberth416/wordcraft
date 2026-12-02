//! House-style rules (private build): a brand kit's words to avoid, patterns and sentence length,
//! underlined like grammar issues, with the preferred wording as the suggestion.
//!
//! One rule set is active at a time ([`install`]); none is installed until a brand kit with
//! rules is chosen, so upstream's behaviour and tests are unchanged.

use std::ops::Range;
use std::sync::RwLock;
use std::sync::atomic::Ordering;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use wordcraft_proof::{Issue, IssueKind, ProofLang};

/// One rule: words or a pattern to flag, and what to say about them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Rule {
    /// A word or phrase (matched as whole words), or a regular expression with `regex`.
    pub find: String,
    pub regex: bool,
    /// The preferred wording, offered as the fix.
    pub instead: Option<String>,
    /// Why (shown on the underline). Empty: "House style: avoid …".
    pub message: String,
    pub case_sensitive: bool,
}

/// A brand kit's rules.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleSet {
    pub rules: Vec<Rule>,
    /// Flag sentences longer than this many words.
    pub max_sentence_words: Option<u32>,
}

impl RuleSet {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.max_sentence_words.is_none()
    }
}

struct Compiled {
    re: Regex,
    rule: Rule,
}

struct Active {
    compiled: Vec<Compiled>,
    max_words: Option<u32>,
}

static ACTIVE: RwLock<Option<Active>> = RwLock::new(None);

/// The longest pattern accepted, and the most rules.
const MAX_PATTERN: usize = 500;
const MAX_RULES: usize = 500;

/// Checks a rule set: every pattern compiles. `Err` names the rules that don't.
pub fn check(set: &RuleSet) -> Result<(), String> {
    compile(set).map(|_| ())
}

fn compile(set: &RuleSet) -> Result<Vec<Compiled>, String> {
    if set.rules.len() > MAX_RULES {
        return Err(format!("at most {MAX_RULES} rules"));
    }
    let mut out = Vec::new();
    let mut bad = Vec::new();
    for rule in &set.rules {
        let find = rule.find.trim();
        if find.is_empty() {
            continue;
        }
        if find.len() > MAX_PATTERN {
            bad.push(format!("\"{}…\": too long", find.chars().take(20).collect::<String>()));
            continue;
        }
        let pattern = if rule.regex { find.to_string() } else { format!(r"\b{}\b", regex::escape(find)) };
        match RegexBuilder::new(&pattern).case_insensitive(!rule.case_sensitive).size_limit(1 << 20).build() {
            Ok(re) => out.push(Compiled { re, rule: rule.clone() }),
            Err(e) => bad.push(format!("\"{find}\": {e}")),
        }
    }
    if bad.is_empty() { Ok(out) } else { Err(format!("these rules can't be used: {}", bad.join("; "))) }
}

/// Makes `set` the active rules (`None` or an empty set: none). Re-proofs through
/// [`crate::generation`].
pub fn install(set: Option<&RuleSet>) -> Result<(), String> {
    let active = match set.filter(|s| !s.is_empty()) {
        Some(s) => Some(Active { compiled: compile(s)?, max_words: s.max_sentence_words.filter(|n| *n > 0) }),
        None => None,
    };
    if let Ok(mut slot) = ACTIVE.write() {
        *slot = active;
    }
    crate::GENERATION.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Whether a rule set is active.
pub fn active() -> bool {
    ACTIVE.read().is_ok_and(|a| a.is_some())
}

/// The active rules' issues in `text`. House style applies whatever language the text is in:
/// the patterns decide.
pub fn issues(text: &str, _spans: &[(Range<usize>, ProofLang)]) -> Vec<Issue> {
    let Ok(guard) = ACTIVE.read() else { return Vec::new() };
    let Some(active) = guard.as_ref() else { return Vec::new() };
    if text.trim().is_empty() || text.len() > 100_000 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for c in &active.compiled {
        for m in c.re.find_iter(text).take(200) {
            if m.start() == m.end() || m.as_str().contains('\u{1}') {
                continue;
            }
            let message = if c.rule.message.trim().is_empty() {
                match &c.rule.instead {
                    Some(i) if !i.is_empty() => format!("House style: use \"{i}\" instead of \"{}\".", m.as_str()),
                    _ => format!("House style: avoid \"{}\".", m.as_str()),
                }
            } else {
                c.rule.message.clone()
            };
            let suggestions = c.rule.instead.iter().filter(|i| !i.is_empty()).map(|i| matched_case(m.as_str(), i)).collect();
            out.push(Issue { start: m.start(), end: m.end(), kind: IssueKind::Grammar, message, suggestions, lang: ProofLang::default() });
        }
    }
    if let Some(max) = active.max_words {
        for (start, end, words) in sentences(text) {
            if words > max as usize {
                out.push(Issue {
                    start,
                    end,
                    kind: IssueKind::Grammar,
                    message: format!("House style: sentences of at most {max} words (this one has {words})."),
                    suggestions: Vec::new(),
                    lang: ProofLang::default(),
                });
            }
        }
    }
    out.sort_by_key(|i| (i.start, i.end));
    out
}

/// `instead` with the first letter in capitals when `found` starts with one.
fn matched_case(found: &str, instead: &str) -> String {
    if found.chars().next().is_some_and(char::is_uppercase) {
        let mut c = instead.chars();
        match c.next() {
            Some(f) => f.to_uppercase().chain(c).collect(),
            None => String::new(),
        }
    } else {
        instead.to_string()
    }
}

/// Sentences as (start, end, word count): split after `.`, `!` or `?` followed by a space.
fn sentences(text: &str) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    let mut words = 0;
    let mut in_word = false;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c.is_alphanumeric() {
            if start.is_none() {
                start = Some(i);
            }
            if !in_word {
                words += 1;
                in_word = true;
            }
        } else if !(in_word && matches!(c, '\'' | '’' | '-')) {
            in_word = false;
        }
        let ends = matches!(c, '.' | '!' | '?') && chars.peek().is_none_or(|(_, n)| n.is_whitespace());
        if (ends || chars.peek().is_none())
            && let Some(s) = start.take()
        {
            out.push((s, i + c.len_utf8(), words));
            words = 0;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_patterns_and_long_sentences_are_flagged_with_fixes() {
        let set = RuleSet {
            rules: vec![
                Rule { find: "utilize".into(), instead: Some("use".into()), ..Default::default() },
                Rule { find: r"\b\d+ percent\b".into(), regex: true, message: "Write % with numbers.".into(), ..Default::default() },
            ],
            max_sentence_words: Some(5),
        };
        install(Some(&set)).unwrap();
        let text = "Utilize it. Sales grew 12 percent this year in every single region.";
        let found = issues(text, &[]);
        let fix = found.iter().find(|i| &text[i.start..i.end] == "Utilize").expect("utilize");
        assert_eq!(fix.suggestions, ["Use"]);
        assert!(fix.message.contains("use"));
        assert!(found.iter().any(|i| &text[i.start..i.end] == "12 percent" && i.message == "Write % with numbers."));
        assert!(found.iter().any(|i| i.message.contains("at most 5 words")));
        assert!(!found.iter().any(|i| &text[i.start..i.end] == "Utilize it."), "a short sentence is fine");
        // Whole words only.
        assert!(issues("The utilizer.", &[]).is_empty());
        install(None).unwrap();
        assert!(issues(text, &[]).is_empty());
        assert!(!active());
    }

    #[test]
    fn bad_patterns_are_refused_with_their_names() {
        let set = RuleSet { rules: vec![Rule { find: "(unclosed".into(), regex: true, ..Default::default() }], max_sentence_words: None };
        assert!(check(&set).unwrap_err().contains("(unclosed"));
    }

    #[test]
    fn sentences_are_counted() {
        assert_eq!(sentences("One two. Three four five!"), [(0, 8, 2), (9, 25, 3)]);
        assert_eq!(sentences("It's well-known"), [(0, 15, 2)]);
    }
}
