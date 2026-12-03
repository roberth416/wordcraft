//! "Build a chart with AI": the provider reads the table the cursor is in (or the selected text,
//! or the document) and a request ("sales by month as a line"), and answers with a chart's data.
//! The chart goes in through upstream's `insert.chart`, under the table when there is one, as a
//! tracked insertion by the provider, so it can be rejected like any other AI change.
//!
//! The provider is told to use only numbers from the text. Each value in its reply is checked
//! against the numbers in what it was sent, and those it can't find are reported as
//! `unverified`, never silently trusted.

use serde_json::{Value, json};
use wordcraft_engine::cmd::fork::{as_author, call, mark_inserted};
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Session};

use crate::features::{self, json_in};
use crate::{AiError, Cancel, Feature, Provider, Request, provider_for};

/// At most this many characters of document text go with a chart request.
pub const MAX_CONTEXT: usize = 12_000;

const TYPES: [&str; 9] = ["column", "columnStacked", "bar", "barStacked", "line", "area", "pie", "doughnut", "scatter"];

const SYSTEM: &str = r#"You turn data in a document into a chart. Reply with JSON only, no other text:
{"type": "column|columnStacked|bar|barStacked|line|area|pie|doughnut|scatter", "title": string or null, "categories": [string], "series": [{"name": string, "values": [number or null]}], "legend": "right|left|top|bottom|none"}
Rules:
- Use only numbers that appear in the data given. Never invent, estimate or round them. A missing value is null.
- One value per category in every series, in the same order as the categories.
- Lines for change over time; pie or doughnut only for parts of one whole with a single series.
- If the data can't make the chart asked for, reply {"error": "one sentence saying why"}."#;

/// What a chart is built from: the cursor's table, else the selected paragraphs (the whole
/// document when nothing is selected), as text.
pub fn context(s: &Session) -> String {
    if let Some(table) = wordcraft_charts::table_text(s) {
        return format!("A table (tab-separated, first row as written):\n{table}");
    }
    let paras = crate::scope(s, false);
    let refs: Vec<&features::Para> = paras.iter().collect();
    let (text, _) = features::numbered(&refs, MAX_CONTEXT);
    format!("Document text:\n{text}")
}

/// The request sent to the provider.
pub fn request(context: &str, ask: &str) -> Request {
    Request::new(SYSTEM, format!("Chart wanted: {}\n\n{context}", ask.trim()), 4096)
}

/// A planned chart: `insert.chart`'s parameters, and the values not found in the text sent.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartPlan {
    pub params: Value,
    pub unverified: usize,
}

/// Asks `provider` for a chart. Blocking: run it on a worker thread in the window.
pub fn plan(provider: &dyn Provider, context: &str, ask: &str, on_text: &mut dyn FnMut(&str), cancel: &Cancel) -> Result<ChartPlan, AiError> {
    if ask.trim().is_empty() {
        return Err(AiError::BadReply("say what chart you want".into()));
    }
    let reply = provider.complete(&request(context, ask), on_text, cancel)?;
    parse(&reply, context)
}

/// The chart in a reply, checked: a known type, string categories, named series of numbers.
pub fn parse(reply: &str, context: &str) -> Result<ChartPlan, AiError> {
    let v = json_in(reply)?;
    if let Some(why) = v.get("error").and_then(Value::as_str) {
        return Err(AiError::BadReply(format!("the AI couldn't make that chart: {why}")));
    }
    let bad = |what: &str| AiError::BadReply(format!("the AI's chart had {what}"));
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("column");
    if !TYPES.contains(&kind) {
        return Err(bad("an unknown chart type"));
    }
    let categories: Vec<String> = v
        .get("categories")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|c| c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string())).collect())
        .unwrap_or_default();
    let known = numbers_in(context);
    let mut unverified = 0;
    let mut series = Vec::new();
    for s in v.get("series").and_then(Value::as_array).into_iter().flatten() {
        let name = s.get("name").and_then(Value::as_str).unwrap_or("Series").to_string();
        let mut values = Vec::new();
        for x in s.get("values").and_then(Value::as_array).into_iter().flatten() {
            match x {
                Value::Null => values.push(Value::Null),
                Value::Number(n) => {
                    let f = n.as_f64().ok_or_else(|| bad("a number out of range"))?;
                    if !known.iter().any(|k| (k - f).abs() <= 1e-9 * f.abs().max(1.0)) {
                        unverified += 1;
                    }
                    values.push(json!(f));
                }
                _ => return Err(bad("a value that isn't a number")),
            }
        }
        series.push(json!({"name": name, "values": values}));
    }
    if series.is_empty() {
        return Err(bad("no data"));
    }
    let mut params = json!({"type": kind, "data": {"categories": categories, "series": series}});
    if let Some(title) = v.get("title").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
        params["title"] = json!(title);
    }
    if let Some(legend) = v.get("legend").and_then(Value::as_str).filter(|l| ["right", "left", "top", "bottom", "none"].contains(l)) {
        params["legend"] = json!(legend);
    }
    Ok(ChartPlan { params, unverified })
}

/// Every number written in `text`, read as table cells are (`$1,200`, `45%`, `(30)`).
fn numbers_in(text: &str) -> Vec<f64> {
    text.split(|c: char| c.is_whitespace() || matches!(c, ';' | ':' | '|' | '"' | '[' | ']' | '¶' | '='))
        .filter_map(|t| {
            let t = t.trim_matches(|c: char| matches!(c, ',' | '.' | '!' | '?' | '\'' | '“' | '”'));
            wordcraft_engine::cmd::table_formula::parse_number(t, None)
        })
        .collect()
}

/// Inserts a planned chart as a tracked insertion by `author`: under the cursor's table, or at
/// the cursor.
pub fn apply(s: &mut Session, author: &str, plan: &ChartPlan) -> CmdResult {
    let params = plan.params.clone();
    let out = as_author(s, Some(author.to_string()), true, |s| {
        let out = match wordcraft_charts::cursor_table(s) {
            Some((table, _)) => wordcraft_charts::insert_after(s, &table, &params),
            None => call(s, "insert.chart", &params),
        }?;
        // `insert.chart` selects the chart it added, untracked: track it as the AI's.
        mark_inserted(s)?;
        Ok(out)
    })?;
    let mut out = if out.is_object() { out } else { json!({}) };
    out["author"] = json!(author);
    out["unverified"] = json!(plan.unverified);
    Ok(out)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("ai.chart", "Build a Chart with AI…", "AI › Charts", chart_cmd)
            .params(r#"{"request": string (e.g. "monthly sales as a line"), "provider"?: provider id} (reads the cursor's table, else the selection or document)"#),
        CommandSpec::new("ai.applyChart", "Add AI Chart", "AI › Charts", apply_cmd)
            .params(r#"{"author": string, "params": insert.chart's params, "unverified"?: number}"#),
    ]
}

/// `ai.applyChart`: a chart planned on a worker thread, put in by the window.
fn apply_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let author = crate::author_of(v)?;
    let params = v.get("params").filter(|p| p.is_object()).cloned().ok_or_else(|| CmdError::Params("`params`: insert.chart's parameters".into()))?;
    let unverified = v.get("unverified").and_then(Value::as_u64).unwrap_or(0) as usize;
    apply(s, &author, &ChartPlan { params, unverified })
}

fn chart_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let ask = crate::text_param(v, "request", 2000)?.to_string();
    let provider = provider_for(Feature::Charts, v.get("provider").and_then(Value::as_str)).map_err(crate::ai_error)?;
    let plan = plan(provider.as_ref(), &context(s), &ask, &mut |_| {}, &Cancel::default()).map_err(crate::ai_error)?;
    apply(s, provider.name(), &plan).map_err(|e| match e {
        CmdError::Disabled(m) => CmdError::Failed(m),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_becomes_insert_chart_params_and_unknown_numbers_are_counted() {
        let context = "Month\tSales\nJan\t$1,200\nFeb\t1,500";
        let reply = r#"Here: {"type": "line", "title": "Sales", "categories": ["Jan", "Feb"], "series": [{"name": "Sales", "values": [1200, 1500]}], "legend": "none"}"#;
        let p = parse(reply, context).unwrap();
        assert_eq!(p.unverified, 0);
        assert_eq!(p.params["type"], "line");
        assert_eq!(p.params["data"]["series"][0]["values"], json!([1200.0, 1500.0]));
        assert_eq!(p.params["legend"], "none");
        let made_up = r#"{"type": "column", "categories": ["Jan", "Feb"], "series": [{"name": "Sales", "values": [1200, 9999]}]}"#;
        assert_eq!(parse(made_up, context).unwrap().unverified, 1);
    }

    #[test]
    fn refusals_and_bad_replies_are_errors() {
        assert!(parse(r#"{"error": "no numbers here"}"#, "").unwrap_err().to_string().contains("no numbers here"));
        assert!(parse(r#"{"type": "radar", "series": [{"name": "a", "values": [1]}]}"#, "").is_err());
        assert!(parse(r#"{"type": "pie", "series": [{"name": "a", "values": ["x"]}]}"#, "").is_err());
        assert!(parse(r#"{"type": "pie", "series": []}"#, "").is_err());
    }
}
