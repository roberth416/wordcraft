//! What the AI features send and how their replies become edits, comments and citations.
//!
//! Pure functions only: a document goes in, a request comes out; a reply goes in, a plan comes
//! out. Applying a plan is `lib.rs`'s job, through the engine's tracked-change commands. Every
//! paragraph is numbered as `edit.goto` counts them (body paragraphs from 1, table cells included),
//! so `[¶12]` in a reply and paragraph 12 in the app are the same paragraph.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordcraft_doc::{Document, Path, StoryRef};

use crate::provider::{AiError, Request};

/// The most document text one request carries, in characters.
pub const DOCUMENT_BUDGET: usize = 200_000;
/// The most text one rewrite request carries; a longer selection goes in several.
pub const REWRITE_CHUNK: usize = 12_000;
/// The most comments one AI review adds.
pub const MAX_FINDINGS: usize = 40;
/// The largest paragraph (in words) the word diff compares; a longer one is replaced whole.
const DIFF_LIMIT: usize = 3_000;

/// One body paragraph as the AI features see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Para {
    /// 1-based, as `edit.goto {paragraph}` counts.
    pub n: usize,
    pub path: Path,
    /// The paragraph's text exactly as stored (offsets in edits and comments are into this).
    pub raw: String,
    /// What the model is shown: `raw` for an editable paragraph, else its accepted text without
    /// object markers.
    pub text: String,
    /// Plain text with no pending tracked change and no inline object, field or picture: the
    /// only kind a rewrite may change.
    pub editable: bool,
    pub in_table: bool,
}

/// Every body paragraph, numbered.
pub fn paragraphs(doc: &Document) -> Vec<Para> {
    doc.para_paths(StoryRef::Body)
        .into_iter()
        .enumerate()
        .filter_map(|(i, path)| {
            let p = doc.para(StoryRef::Body, &path)?;
            let objects = p.text.contains('\u{FFFC}');
            let tracked = p.runs.iter().any(|r| r.props.ins.is_some() || r.props.del.is_some()) || p.mark.ins.is_some() || p.mark.del.is_some();
            let editable = !objects && !tracked;
            let text = if editable { p.text.clone() } else { p.final_text().replace('\u{FFFC}', "") };
            Some(Para { n: i + 1, in_table: path.0.len() > 1, raw: p.text.clone(), text, editable, path })
        })
        .collect()
}

/// The paragraphs a selection from `a` to `b` touches (whole paragraphs, in order).
pub fn between<'a>(paras: &'a [Para], a: &Path, b: &Path) -> Vec<&'a Para> {
    let (lo, hi) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    paras.iter().filter(|p| p.path.0 >= lo.0 && p.path.0 <= hi.0).collect()
}

/// The paragraphs as numbered lines for a prompt, up to `budget` characters; whether any were
/// left out.
pub fn numbered(paras: &[&Para], budget: usize) -> (String, bool) {
    let mut out = String::new();
    for p in paras {
        let tags = match (p.in_table, p.editable) {
            (true, true) => " table",
            (true, false) => " table fixed",
            (false, false) => " fixed",
            (false, true) => "",
        };
        let line = format!("[¶{}{tags}] {}\n", p.n, p.text);
        if out.len() + line.len() > budget {
            return (out, true);
        }
        out.push_str(&line);
    }
    (out, false)
}

/// The JSON inside a reply: the first `[` or `{` to the matching last `]` or `}`, so a reply
/// wrapped in a code fence or a sentence of preamble still reads.
pub fn json_in(reply: &str) -> Result<Value, AiError> {
    let start = reply.find(['[', '{']).ok_or_else(|| AiError::BadReply("no JSON in the reply".into()))?;
    let close = if reply[start..].starts_with('[') { ']' } else { '}' };
    let end = reply.rfind(close).filter(|e| *e > start).ok_or_else(|| AiError::BadReply("the reply's JSON isn't closed".into()))?;
    serde_json::from_str(&reply[start..=end]).map_err(|e| AiError::BadReply(format!("the reply's JSON doesn't parse: {e}")))
}

/// An object's list under `key`, or the value itself when it is already a list.
fn list<'a>(v: &'a Value, key: &str) -> Vec<&'a Value> {
    match v {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => v.get(key).and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn number(v: &Value, key: &str) -> Option<usize> {
    v.get(key).and_then(|n| n.as_u64().or_else(|| n.as_str().and_then(|s| s.trim().trim_start_matches('¶').parse().ok()))).map(|n| n as usize)
}

// ---------------------------------------------------------------- rewriting

const REWRITE_SYSTEM: &str = "You are an editor working inside a word processor. You receive numbered paragraphs as lines \
like `[¶3] text`. Apply the user's instruction to them.

Rules:
- Reply with ONLY a JSON array of objects {\"paragraph\": number, \"text\": string}, one for each paragraph you change.
- Leave out paragraphs you don't change.
- Never change a paragraph marked `fixed`.
- Keep each paragraph one paragraph: no line breaks inside \"text\". Don't add, remove, merge or split paragraphs.
- Keep facts, names, numbers and meaning unless the instruction asks otherwise.
- Write in the document's language.";

/// A change to one range of one paragraph, applied as a tracked replacement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub path: Vec<u32>,
    pub start: usize,
    pub end: usize,
    pub text: String,
    /// The paragraph's whole text when the edit was planned: an edit is skipped when the
    /// paragraph no longer reads this way.
    pub expect: String,
}

/// What a rewrite reply comes to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RewritePlan {
    pub edits: Vec<Edit>,
    /// Paragraphs the reply changed.
    pub changed: Vec<usize>,
    /// Why parts of the reply weren't used ("¶4 is fixed: it has a picture or a pending change").
    pub refused: Vec<String>,
}

/// The rewrite request for `paras` (which may include fixed ones, for context).
pub fn rewrite_request(paras: &[&Para], instruction: &str, style: Option<&str>) -> Request {
    let mut system = REWRITE_SYSTEM.to_string();
    if let Some(style) = style.filter(|s| !s.trim().is_empty()) {
        system.push_str("\n\nWrite in this voice:\n");
        system.push_str(style);
    }
    let (doc, _) = numbered(paras, REWRITE_CHUNK * 2);
    Request::new(system, format!("Instruction: {}\n\nParagraphs:\n{doc}", instruction.trim()), 8192)
}

/// `paras` in groups of whole paragraphs under [`REWRITE_CHUNK`] characters each.
pub fn chunks<'a>(paras: &[&'a Para]) -> Vec<Vec<&'a Para>> {
    let mut out: Vec<Vec<&Para>> = Vec::new();
    let mut size = 0;
    for p in paras {
        if out.is_empty() || (size + p.text.len() > REWRITE_CHUNK && !out.last().is_some_and(Vec::is_empty)) {
            out.push(Vec::new());
            size = 0;
        }
        size += p.text.len();
        if let Some(last) = out.last_mut() {
            last.push(p);
        }
    }
    out
}

/// The edits a rewrite reply asks for, word by word, for the paragraphs in `paras` only.
pub fn plan_rewrite(paras: &[&Para], reply: &str) -> Result<RewritePlan, AiError> {
    let value = json_in(reply)?;
    let mut plan = RewritePlan::default();
    for item in list(&value, "paragraphs") {
        let (Some(n), Some(text)) = (number(item, "paragraph"), item.get("text").and_then(Value::as_str)) else {
            plan.refused.push("an entry without a paragraph number and text".into());
            continue;
        };
        let Some(para) = paras.iter().find(|p| p.n == n) else {
            plan.refused.push(format!("¶{n} wasn't part of the request"));
            continue;
        };
        if !para.editable {
            plan.refused.push(format!("¶{n} is fixed: it has a picture, field or pending change"));
            continue;
        }
        if text.contains(['\n', '\r']) {
            plan.refused.push(format!("¶{n} came back as more than one paragraph"));
            continue;
        }
        if text == para.raw {
            continue;
        }
        if text.trim().is_empty() && !para.raw.trim().is_empty() {
            plan.refused.push(format!("¶{n} came back empty"));
            continue;
        }
        for (start, end, new) in word_diff(&para.raw, text) {
            plan.edits.push(Edit { path: para.path.0.clone(), start, end, text: new, expect: para.raw.clone() });
        }
        plan.changed.push(n);
    }
    Ok(plan)
}

/// Words, runs of spaces and single other characters, with their byte offsets.
fn tokens(s: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None::<(usize, u8)>;
    let class = |c: char| {
        if c.is_alphanumeric() || c == '\'' || c == '’' {
            1u8
        } else if c.is_whitespace() {
            2
        } else {
            3
        }
    };
    for (i, c) in s.char_indices() {
        let k = class(c);
        match start {
            // The same kind of word or space run continues (punctuation is one character each).
            Some((_, kind)) if kind == k && k != 3 => {}
            Some((from, _)) => {
                out.push((from, &s[from..i]));
                start = Some((i, k));
            }
            None => start = Some((i, k)),
        }
    }
    if let Some((from, _)) = start {
        out.push((from, &s[from..]));
    }
    out
}

/// The changes that turn `old` into `new`, as (start, end, replacement) byte ranges of `old`,
/// in order. Equal words are left alone, so their formatting and any comment on them stay.
pub fn word_diff(old: &str, new: &str) -> Vec<(usize, usize, String)> {
    let a = tokens(old);
    let b = tokens(new);
    if a.len() > DIFF_LIMIT || b.len() > DIFF_LIMIT {
        return vec![(0, old.len(), new.to_string())];
    }
    let (n, m) = (a.len(), b.len());
    // lcs[i][j]: the longest common run of tokens from a[i..] and b[j..].
    let mut lcs = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[at(i, j)] = if a[i].1 == b[j].1 { lcs[at(i + 1, j + 1)] + 1 } else { lcs[at(i + 1, j)].max(lcs[at(i, j + 1)]) };
        }
    }
    let offset = |i: usize| a.get(i).map_or(old.len(), |t| t.0);
    let mut out = Vec::new();
    let mut group: Option<(usize, usize, String)> = None;
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i].1 == b[j].1 {
            out.extend(group.take());
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[at(i, j + 1)] >= lcs[at(i + 1, j)]) {
            let g = group.get_or_insert_with(|| (offset(i), offset(i), String::new()));
            g.2.push_str(b[j].1);
            j += 1;
        } else {
            let g = group.get_or_insert_with(|| (offset(i), offset(i), String::new()));
            g.1 = a[i].0 + a[i].1.len();
            i += 1;
        }
    }
    out.extend(group);
    out
}

// ---------------------------------------------------------------- reviewing

const REVIEW_SYSTEM: &str = "You review documents inside a word processor. You receive numbered paragraphs as lines like \
`[¶3] text`. Find real problems a careful editor would flag:
- contradictions between parts of the document,
- numbers that disagree with a table or with other text,
- unclear or ambiguous sentences,
- references to things that aren't there (a figure, a section, an attachment),
- inconsistent names or terms.

Reply with ONLY a JSON array of objects {\"paragraph\": number, \"quote\": string, \"kind\": string, \"comment\": string}.
\"quote\" is a short exact copy (a few words) of the text the comment is about, from that paragraph.
\"kind\" is one of: contradiction, number, unclear, reference, consistency, other.
\"comment\" says what is wrong and what to do, in one or two sentences, in the document's language.
Flag at most 40 problems, the most important first. If there are none, reply [].";

/// One comment to add.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentPlan {
    pub path: Vec<u32>,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub expect: String,
}

pub fn review_request(paras: &[&Para], style: Option<&str>) -> Request {
    let (doc, cut) = numbered(paras, DOCUMENT_BUDGET);
    let mut system = REVIEW_SYSTEM.to_string();
    if let Some(style) = style.filter(|s| !s.trim().is_empty()) {
        system.push_str("\n\nThe author's house style, for judging tone and terms:\n");
        system.push_str(style);
    }
    let note = if cut { "\n(The document continues; review what is shown.)" } else { "" };
    Request::new(system, format!("Document:\n{doc}{note}"), 4096)
}

fn kind_label(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "contradiction" => "Contradiction",
        "number" | "numbers" => "Numbers don't match",
        "unclear" => "Unclear",
        "reference" => "Missing reference",
        "consistency" => "Inconsistent",
        _ => "Note",
    }
}

/// Where `quote` is in `raw`: an exact match, else one ignoring case (ASCII), else `None`.
fn find_quote(raw: &str, quote: &str) -> Option<(usize, usize)> {
    let quote = quote.trim().trim_matches(['"', '“', '”']);
    if quote.is_empty() {
        return None;
    }
    if let Some(at) = raw.find(quote) {
        return Some((at, at + quote.len()));
    }
    if quote.is_ascii() {
        let lower = raw.to_ascii_lowercase();
        if let Some(at) = lower.find(&quote.to_ascii_lowercase())
            && raw.is_char_boundary(at)
            && raw.is_char_boundary(at + quote.len())
        {
            return Some((at, at + quote.len()));
        }
    }
    None
}

/// The comments a review reply asks for: each on its quote, or on the whole paragraph when the
/// quote isn't found; one per place.
pub fn plan_review(paras: &[&Para], reply: &str) -> Result<Vec<CommentPlan>, AiError> {
    let value = json_in(reply)?;
    let mut out: Vec<CommentPlan> = Vec::new();
    for item in list(&value, "findings") {
        if out.len() >= MAX_FINDINGS {
            break;
        }
        let (Some(n), Some(comment)) = (number(item, "paragraph"), item.get("comment").and_then(Value::as_str)) else { continue };
        if comment.trim().is_empty() {
            continue;
        }
        let Some(para) = paras.iter().find(|p| p.n == n) else { continue };
        let quote = item.get("quote").and_then(Value::as_str).unwrap_or("");
        let (start, end) = if para.editable { find_quote(&para.raw, quote) } else { None }.unwrap_or((0, para.raw.len()));
        if out.iter().any(|c| c.path == para.path.0 && c.start == start && c.end == end) {
            continue;
        }
        let kind = kind_label(item.get("kind").and_then(Value::as_str).unwrap_or(""));
        out.push(CommentPlan { path: para.path.0.clone(), start, end, text: format!("{kind}: {}", comment.trim()), expect: para.raw.clone() });
    }
    Ok(out)
}

// ---------------------------------------------------------------- asking

const ASK_SYSTEM: &str = "You answer questions about a document open in a word processor. You receive its numbered \
paragraphs as lines like `[¶3] text`. Answer only from the document. After each statement, cite the paragraphs it \
comes from as [¶3] or [¶3, ¶7]. If the document doesn't answer the question, say so plainly. Be concise. Answer in \
the language of the question.";

/// A paragraph an answer cites, with the paragraph's first words so it can still be found after
/// edits above it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub paragraph: usize,
    pub snippet: String,
}

pub fn ask_request(paras: &[&Para], question: &str, history: &[(String, String)]) -> Request {
    let (doc, cut) = numbered(paras, DOCUMENT_BUDGET);
    let note = if cut { "\n(The document continues past this point.)" } else { "" };
    use crate::provider::{Message, Role};
    // User (the document), assistant, then the last few questions and answers alternating, then
    // the new question: every provider wants the turns to alternate.
    let mut request = Request::new(ASK_SYSTEM, format!("Document:\n{doc}{note}"), 2048);
    request.messages.push(Message { role: Role::Assistant, content: "I've read the document. What would you like to know?".into() });
    for (q, a) in history.iter().rev().take(6).rev() {
        request.messages.push(Message { role: Role::User, content: q.clone() });
        request.messages.push(Message { role: Role::Assistant, content: a.clone() });
    }
    request.messages.push(Message { role: Role::User, content: question.trim().to_string() });
    request
}

/// The first words of a paragraph, for finding it again.
pub fn snippet(text: &str) -> String {
    text.split_whitespace().take(8).collect::<Vec<_>>().join(" ")
}

/// The paragraphs an answer cites (`[¶12]`, `[¶3, ¶7]`, `¶4–6`), each once, in order of first
/// mention, that exist in `paras`.
pub fn citations(answer: &str, paras: &[Para]) -> Vec<Citation> {
    let mut out: Vec<Citation> = Vec::new();
    let mut add = |n: usize| {
        if let Some(p) = paras.get(n.wrapping_sub(1))
            && !out.iter().any(|c| c.paragraph == n)
        {
            out.push(Citation { paragraph: n, snippet: snippet(&p.text) });
        }
    };
    let mut rest = answer;
    while let Some(at) = rest.find('¶') {
        rest = &rest[at + '¶'.len_utf8()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(first) = digits.parse::<usize>() else { continue };
        let after = &rest[digits.len()..];
        // A range: ¶4–6 or ¶4-6.
        let range_end = after
            .strip_prefix(['–', '-'])
            .map(|r| r.trim_start_matches('¶'))
            .and_then(|r| r.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<usize>().ok());
        match range_end {
            Some(last) if last >= first && last - first < 50 => (first..=last).for_each(&mut add),
            _ => add(first),
        }
    }
    out
}

/// Where a citation's paragraph is now: its number when that paragraph still starts with its
/// snippet, else the nearest paragraph that does, else its number as it stands.
pub fn resolve(paras: &[Para], citation: &Citation) -> Option<Path> {
    let n = citation.paragraph;
    let matches = |p: &Para| !citation.snippet.is_empty() && snippet(&p.text) == citation.snippet;
    if let Some(p) = paras.get(n.wrapping_sub(1))
        && (citation.snippet.is_empty() || matches(p))
    {
        return Some(p.path.clone());
    }
    paras.iter().filter(|p| matches(p)).min_by_key(|p| p.n.abs_diff(n)).or_else(|| paras.get(n.wrapping_sub(1))).map(|p| p.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(paras: &[&str]) -> Document {
        Document::from_text(&paras.join("\n"))
    }

    #[test]
    fn word_diff_changes_only_the_words_that_differ() {
        let edits = word_diff("The quick brown fox jumps.", "The slow brown fox leaps.");
        assert_eq!(edits, vec![(4, 9, "slow".into()), (20, 25, "leaps".into())]);
        let old = "Keep this, add here.";
        let new = "Keep this, add more here.";
        let edits = word_diff(old, new);
        assert_eq!(edits.len(), 1, "{edits:?}");
        let (s, e, t) = &edits[0];
        assert_eq!(format!("{}{}{}", &old[..*s], t, &old[*e..]), new, "applying the edit gives the new text");
    }

    #[test]
    fn word_diff_reproduces_the_new_text_when_applied_back_to_front() {
        for (old, new) in [("a b c d", "a x c y z"), ("", "new text"), ("all gone", ""), ("Héllo wörld, ok", "Hello world, OK!")] {
            let mut text = old.to_string();
            for (s, e, t) in word_diff(old, new).into_iter().rev() {
                text.replace_range(s..e, &t);
            }
            assert_eq!(text, new, "{old:?} → {new:?}");
        }
    }

    #[test]
    fn paragraphs_are_numbered_like_edit_goto_and_fixed_ones_are_marked() {
        let d = doc(&["First.", "Second."]);
        let paras = paragraphs(&d);
        assert_eq!(paras.iter().map(|p| p.n).collect::<Vec<_>>(), [1, 2]);
        assert!(paras.iter().all(|p| p.editable));
        let all: Vec<&Para> = paras.iter().collect();
        let (text, cut) = numbered(&all, 1000);
        assert_eq!(text, "[¶1] First.\n[¶2] Second.\n");
        assert!(!cut);
    }

    #[test]
    fn a_rewrite_reply_becomes_word_edits_and_refuses_what_it_must() {
        let d = doc(&["The quick brown fox.", "Second line."]);
        let paras = paragraphs(&d);
        let all: Vec<&Para> = paras.iter().collect();
        let reply = "Here you go:\n```json\n[{\"paragraph\": 1, \"text\": \"The slow brown fox.\"}, {\"paragraph\": 2, \"text\": \"Two\\nlines\"}, {\"paragraph\": 9, \"text\": \"x\"}]\n```";
        let plan = plan_rewrite(&all, reply).unwrap();
        assert_eq!(plan.changed, vec![1]);
        assert_eq!(plan.edits.len(), 1);
        assert_eq!((plan.edits[0].start, plan.edits[0].end, plan.edits[0].text.as_str()), (4, 9, "slow"));
        assert_eq!(plan.refused.len(), 2, "{:?}", plan.refused);
    }

    #[test]
    fn review_comments_anchor_on_their_quote_or_the_whole_paragraph() {
        let d = doc(&["Revenue grew 10% in 2025.", "See Figure 9."]);
        let paras = paragraphs(&d);
        let all: Vec<&Para> = paras.iter().collect();
        let reply = r#"[{"paragraph":1,"quote":"grew 10%","kind":"number","comment":"Table 2 says 12%."},
                        {"paragraph":2,"quote":"not in the text","kind":"reference","comment":"There is no Figure 9."},
                        {"paragraph":1,"quote":"grew 10%","kind":"number","comment":"Duplicate."}]"#;
        let plan = plan_review(&all, reply).unwrap();
        assert_eq!(plan.len(), 2, "the duplicate place is skipped");
        assert_eq!((plan[0].start, plan[0].end), (8, 16));
        assert!(plan[0].text.starts_with("Numbers don't match:"));
        assert_eq!((plan[1].start, plan[1].end), (0, "See Figure 9.".len()), "unfound quote → whole paragraph");
    }

    #[test]
    fn citations_are_read_and_found_again_after_edits_above() {
        let d = doc(&["Intro.", "Prices rise in March for all members.", "Closing."]);
        let paras = paragraphs(&d);
        let cites = citations("Prices rise in March [¶2]. See also ¶1–3 and [¶2, ¶9].", &paras);
        assert_eq!(cites.iter().map(|c| c.paragraph).collect::<Vec<_>>(), [2, 1, 3]);
        assert_eq!(cites[0].snippet, "Prices rise in March for all members.");
        // A paragraph inserted above: ¶2 is now "New first.", the cited one is ¶3.
        let moved = doc(&["New first.", "Intro.", "Prices rise in March for all members.", "Closing."]);
        let now = paragraphs(&moved);
        assert_eq!(resolve(&now, &cites[0]), Some(now[2].path.clone()));
    }

    #[test]
    fn json_is_found_inside_chatter() {
        assert!(json_in("Sure! [1, 2] done").unwrap().is_array());
        assert!(json_in("no json here").is_err());
        assert!(json_in(r#"{"findings": []}"#).unwrap().is_object());
    }

    #[test]
    fn chunks_keep_paragraphs_whole() {
        let big = "x".repeat(REWRITE_CHUNK - 10);
        let d = doc(&[&big, "small", &big]);
        let paras = paragraphs(&d);
        let all: Vec<&Para> = paras.iter().collect();
        let parts = chunks(&all);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts.iter().map(Vec::len).sum::<usize>(), 3);
    }
}
