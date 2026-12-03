//! Smart templates for the private build.
//!
//! A template is any document with `{{placeholders}}` in it ("Dear {{First name}}, your order
//! {{Order}} …"). Three ways to fill it:
//!
//! - **Fill now** (`template.fill`): put values in by hand, once; each `{{name}}` becomes its
//!   text.
//! - **Mail merge** (`template.load`, then Mailings › Preview / Finish & Merge): rows from a
//!   [`Source`] (CSV, Google Sheets, Shopify, QuickBooks) become the merge's recipients, through
//!   upstream's own mail merge, so preview, merge to one document per record, and `.docx` merge
//!   fields work as they always have. `template.convert` turns the placeholders into merge
//!   fields first.
//! - **Scripts**: every step is a command (`template.*`).
//!
//! Saved sources (no keys) are in `templates.json` in the settings folder; keys and tokens are in
//! the keychain only.

pub mod sources;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
pub use sources::{Source, Table};
use wordcraft_doc::{Pos, StoryRef};
use wordcraft_engine::cmd::fork::call;
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Selection, Session};
use wordcraft_secrets::SecretStore;

/// A saved source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub name: String,
    pub source: Source,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sources {
    pub sources: Vec<Saved>,
}

impl Sources {
    pub fn file() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("templates.json"))
    }

    pub fn load() -> Self {
        Self::file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }
}

struct State {
    sources: Sources,
    path: Option<PathBuf>,
    secrets: Arc<dyn SecretStore>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let mut guard = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.as_mut().map(f)
}

/// Starts smart templates: saved sources, where to save them, and the keys' store. Registers the
/// `template.*` commands for sessions made after this call.
pub fn install(sources: Sources, path: Option<PathBuf>, secrets: Arc<dyn SecretStore>) {
    *STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(State { sources, path, secrets });
    wordcraft_engine::cmd::fork::register(specs());
}

/// The saved sources.
pub fn saved() -> Vec<Saved> {
    with_state(|st| st.sources.sources.clone()).unwrap_or_default()
}

/// The keys' store (the keychain in the app).
pub fn secrets() -> Option<Arc<dyn SecretStore>> {
    with_state(|st| st.secrets.clone())
}

// ---------------------------------------------------------------- placeholders

/// A placeholder found in the body: its paragraph, byte range, the name inside the braces and
/// the text as written (`{{ Name }}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placeholder {
    pub path: wordcraft_doc::Path,
    pub start: usize,
    pub end: usize,
    pub name: String,
    pub raw: String,
}

/// Every `{{name}}` in the body, in order. A name is 1–80 characters with no braces or line
/// breaks.
pub fn placeholders(s: &Session) -> Vec<Placeholder> {
    let mut out = Vec::new();
    for path in s.doc.para_paths(StoryRef::Body) {
        let Some(p) = s.doc.para(StoryRef::Body, &path) else { continue };
        let text = &p.text;
        let mut from = 0;
        while let Some(open) = text[from..].find("{{").map(|i| i + from) {
            let Some(close) = text[open + 2..].find("}}").map(|i| i + open + 2) else { break };
            let inner = &text[open + 2..close];
            let name = inner.trim();
            if !name.is_empty() && name.chars().count() <= 80 && !inner.contains(['{', '}', '\n', '\u{FFFC}']) {
                out.push(Placeholder {
                    path: path.clone(),
                    start: open,
                    end: close + 2,
                    name: name.to_string(),
                    raw: text[open..close + 2].to_string(),
                });
            }
            from = close + 2;
        }
    }
    out
}

/// The distinct names, in order of first use.
pub fn field_names(s: &Session) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for p in placeholders(s) {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&p.name)) {
            names.push(p.name);
        }
    }
    names
}

fn lookup<'a>(values: &'a [(String, String)], name: &str) -> Option<&'a str> {
    values.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// Replaces each placeholder that has a value with its text (all in the calling command's undo
/// step). Returns (filled count, names with no value).
pub fn fill(s: &mut Session, values: &[(String, String)]) -> Result<(usize, Vec<String>), CmdError> {
    let mut filled = 0;
    let mut missing: Vec<String> = Vec::new();
    // Last first, so earlier offsets stay right.
    for p in placeholders(s).into_iter().rev() {
        let Some(v) = lookup(values, &p.name) else {
            if !missing.iter().any(|m| m.eq_ignore_ascii_case(&p.name)) {
                missing.push(p.name.clone());
            }
            continue;
        };
        select(s, &p);
        if v.is_empty() {
            call(s, "edit.delete", &json!({}))?;
        } else {
            call(s, "text.insert", &json!({"text": v, "raw": true}))?;
        }
        filled += 1;
    }
    missing.reverse();
    Ok((filled, missing))
}

fn select(s: &mut Session, p: &Placeholder) {
    let a = Pos { story: StoryRef::Body, path: p.path.clone(), off: p.start };
    let b = Pos { story: StoryRef::Body, path: p.path.clone(), off: p.end };
    s.sel = Selection { anchor: a, focus: b };
}

// ---------------------------------------------------------------- commands

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("template.fields", "Template Fields", "Mailings › Smart Templates", |s, _| Ok(json!({"fields": field_names(s)}))).pure(),
        CommandSpec::new("template.fill", "Fill Template", "Mailings › Smart Templates", fill_cmd)
            .params(r#"{"values": {name: text}} | {"source": source, "row"?: n (1 = first)} (each {{name}} becomes its text; one undo step)"#),
        CommandSpec::new("template.convert", "Placeholders to Merge Fields", "Mailings › Smart Templates", convert_cmd),
        CommandSpec::new("template.load", "Load Template Data", "Mailings › Smart Templates", load_cmd)
            .params(r#"{"source": {"kind": "csv", "path"} | {"kind": "sheets", "spreadsheet", "range"?} | {"kind": "shopify", "shop", "what"?: "orders|products|customers"} | {"kind": "quickBooks", "realm", "what"?: "Customer|Invoice|Item|Vendor|Estimate|Bill|Employee", "sandbox"?: bool} | saved source name} (the rows become the mail merge's recipients)"#),
        CommandSpec::new("template.useTable", "Use Template Data", "Mailings › Smart Templates", use_table_cmd)
            .params(r#"{"columns": [string], "rows": [[string]]} (rows already read, as the window reads them off the main thread)"#),
        CommandSpec::new("template.sources", "Saved Data Sources", "Mailings › Smart Templates", |_, _| Ok(json!({"sources": saved()}))).pure(),
        CommandSpec::new("template.saveSource", "Save Data Source", "Mailings › Smart Templates", save_source_cmd)
            .pure()
            .params(r#"{"name": string, "source": source (see template.load)} (keys go in the keychain from the window, never here)"#),
        CommandSpec::new("template.removeSource", "Remove Data Source", "Mailings › Smart Templates", remove_source_cmd).pure().params(r#"{"name": string}"#),
    ]
}

fn source_param(v: &Value) -> Result<Source, CmdError> {
    match v.get("source") {
        Some(Value::String(name)) => saved()
            .into_iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .map(|s| s.source)
            .ok_or_else(|| CmdError::Params(format!("there's no saved source called {name}"))),
        Some(raw) => serde_json::from_value(raw.clone()).map_err(|e| CmdError::Params(format!("`source`: {e}"))),
        None => Err(CmdError::Params("`source` is required".into())),
    }
}

/// Reads a source with the installed keys (blocking).
pub fn read_source(source: &Source) -> Result<Table, String> {
    let secrets = secrets().ok_or("smart templates aren't set up in this program")?;
    sources::fetch(source, secrets.as_ref())
}

fn fill_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let values: Vec<(String, String)> = if let Some(map) = v.get("values").and_then(Value::as_object) {
        map.iter().map(|(k, x)| (k.clone(), x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string()))).collect()
    } else if v.get("source").is_some() {
        let table = read_source(&source_param(v)?).map_err(CmdError::Failed)?;
        let row = v.get("row").and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
        table.record(row).ok_or_else(|| CmdError::Params(format!("the data has {} rows", table.rows.len())))?
    } else {
        return Err(CmdError::Params("give `values`, or a `source` and `row`".into()));
    };
    let (filled, missing) = fill(s, &values)?;
    Ok(json!({"filled": filled, "missing": missing}))
}

fn convert_cmd(s: &mut Session, _: &Value) -> CmdResult {
    let found = placeholders(s);
    if found.is_empty() {
        return Err(CmdError::Disabled("there are no {{placeholders}} in this document".into()));
    }
    for p in found.iter().rev() {
        select(s, p);
        call(s, "mailings.insertField", &json!({"field": p.name}))?;
    }
    Ok(json!({"converted": found.len()}))
}

fn use_table(s: &mut Session, table: &Table) -> CmdResult {
    if table.columns.is_empty() || table.rows.is_empty() {
        return Err(CmdError::Failed("the data has no rows".into()));
    }
    let out = call(s, "mailings.recipients", &json!({"rows": table.rows, "fields": table.columns, "headers": false}))?;
    let names = field_names(s);
    let unmatched: Vec<&String> = names.iter().filter(|n| !table.columns.iter().any(|c| c.eq_ignore_ascii_case(n))).collect();
    Ok(json!({"columns": table.columns, "rows": table.rows.len(), "placeholdersWithoutColumn": unmatched, "recipients": out}))
}

fn load_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let table = read_source(&source_param(v)?).map_err(CmdError::Failed)?;
    use_table(s, &table)
}

fn use_table_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let table: Table = serde_json::from_value(v.clone()).map_err(|e| CmdError::Params(format!("{e}")))?;
    use_table(s, &table)
}

fn change(f: impl FnOnce(&mut Sources) -> Result<(), CmdError>) -> CmdResult {
    with_state(|st| {
        f(&mut st.sources)?;
        if let Some(p) = &st.path {
            st.sources.save_to(p).map_err(|e| CmdError::Failed(format!("couldn't save the data sources: {e}")))?;
        }
        Ok(())
    })
    .unwrap_or_else(|| Err(CmdError::Failed("smart templates aren't set up in this program".into())))?;
    Ok(json!({"sources": saved()}))
}

fn save_source_cmd(_: &mut Session, v: &Value) -> CmdResult {
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= 80)
        .ok_or_else(|| CmdError::Params("`name`: 1–80 characters".into()))?
        .to_string();
    let source = source_param(v)?;
    change(|all| {
        all.sources.retain(|s| !s.name.eq_ignore_ascii_case(&name));
        all.sources.push(Saved { name, source });
        Ok(())
    })
}

fn remove_source_cmd(_: &mut Session, v: &Value) -> CmdResult {
    let name = v.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    change(|all| {
        let before = all.sources.len();
        all.sources.retain(|s| !s.name.eq_ignore_ascii_case(&name));
        if all.sources.len() == before { Err(CmdError::Params(format!("there's no saved source called {name}"))) } else { Ok(()) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static TURN: Mutex<()> = Mutex::new(());

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let guard = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        install(Sources::default(), None, Arc::new(wordcraft_secrets::MemoryStore::new()));
        guard
    }

    fn session(text: &str) -> Session {
        Session::new(wordcraft_doc::Document::from_text(text))
    }

    #[test]
    fn placeholders_are_found_and_filled_in_one_undo_step() {
        let _turn = fresh();
        let mut s = session("Dear {{ First name }},\nYour order {{Order}} ships to {{City}}. Thanks, {{first NAME}}.");
        assert_eq!(field_names(&s), ["First name", "Order", "City"]);
        let r = s.run("template.fill", &json!({"values": {"first name": "Ann", "Order": "#1001"}})).unwrap();
        assert_eq!(r["filled"], 3);
        assert_eq!(r["missing"], json!(["City"]));
        let text = s.doc.final_text(StoryRef::Body);
        assert!(text.contains("Dear Ann,") && text.contains("order #1001 ships to {{City}}. Thanks, Ann."), "{text}");
        s.run("edit.undo", &json!({})).unwrap();
        assert!(s.doc.final_text(StoryRef::Body).contains("{{ First name }}"));
    }

    #[test]
    fn a_csv_feeds_the_mail_merge_and_the_merged_document_round_trips() {
        let _turn = fresh();
        let dir = std::env::temp_dir().join(format!("wc-templates-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("people.csv");
        std::fs::write(&csv, "Name,City\nAnn,Leeds\n\"Bob, Jr\",York\n").unwrap();
        let mut s = session("Hello {{Name}} from {{City}}.");
        s.run("template.convert", &json!({})).unwrap();
        assert!(field_names(&s).is_empty(), "placeholders became merge fields");
        let r = s.run("template.load", &json!({"source": {"kind": "csv", "path": csv.to_string_lossy()}})).unwrap();
        assert_eq!(r["rows"], 2);
        assert_eq!(r["placeholdersWithoutColumn"], json!([]));
        let out = dir.join("merged.docx");
        s.run("mailings.finish", &json!({"path": out.to_string_lossy()})).unwrap();
        let mut back = session("");
        back.run("file.open", &json!({"path": out.to_string_lossy()})).unwrap();
        let text = back.doc.final_text(StoryRef::Body);
        assert!(text.contains("Hello Ann from Leeds.") && text.contains("Hello Bob, Jr from York."), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sources_are_saved_without_keys_and_missing_keys_are_explained() {
        let _turn = fresh();
        let mut s = session("x");
        s.run("template.saveSource", &json!({"name": "Shop", "source": {"kind": "shopify", "shop": "my-store.myshopify.com"}})).unwrap();
        let list = s.run("template.sources", &json!({})).unwrap();
        assert_eq!(list["sources"][0]["source"]["what"], "orders");
        assert!(!list.to_string().contains("token"));
        let err = s.run("template.load", &json!({"source": "shop"})).unwrap_err().to_string();
        assert!(err.contains("isn't stored yet"), "{err}");
        s.run("template.removeSource", &json!({"name": "shop"})).unwrap();
        assert!(saved().is_empty());
    }
}
