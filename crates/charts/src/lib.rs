//! Charts from tables, for the private build.
//!
//! `chart.fromTable` reads the table the cursor is in and inserts a chart of it on a new line
//! under the table, through upstream's own `insert.chart`, so the chart is the same editable,
//! `.docx`-saved chart Insert › Chart makes (its data stays inside it). The AI chart builder
//! (`ai.chart` in the AI crate) reads tables with [`table_text`] and places its chart with
//! [`insert_after`].
//!
//! How a table becomes data, by default (`seriesIn: "columns"`):
//!
//! | Region | Holds |
//! | --- | --- |
//! | First row, when it has words | Series names |
//! | First column | Categories (labels along the axis) |
//! | Every other column with a number in it | One series |
//!
//! `seriesIn: "rows"` reads the table turned on its side. Cells are read as numbers the way
//! table formulas read them: currency signs, thousands separators, `%` and accounting
//! parentheses are understood; an empty or wordy cell is a gap in the series.

use serde_json::{Value, json};
use wordcraft_doc::{Path, Pos};
use wordcraft_engine::cmd::fork::call;
use wordcraft_engine::cmd::table_formula::parse_number;
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Selection, Session};

/// At most this many table rows are sent to an AI chart builder.
pub const MAX_TEXT_ROWS: usize = 200;

/// Adds `chart.fromTable` to every registry made after this call.
pub fn register() {
    wordcraft_engine::cmd::fork::register(specs());
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("chart.fromTable", "Chart from Table", "Insert › Illustrations", from_table)
            .params(
                r#"{"type"?: "column|columnStacked|bar|barStacked|line|area|pie|doughnut|scatter" (default column), "title"?: string, "seriesIn"?: "columns" (default) | "rows"}"#,
            )
            .when(in_table),
    ]
}

fn in_table(s: &Session) -> Option<&'static str> {
    if cursor_table(s).is_some() { None } else { Some("put the cursor in a table first") }
}

/// A chart's data: category labels and named series.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChartData {
    pub categories: Vec<String>,
    pub series: Vec<(String, Vec<Option<f64>>)>,
}

impl ChartData {
    /// As `insert.chart`'s `data` parameter.
    pub fn to_json(&self) -> Value {
        json!({
            "categories": self.categories,
            "series": self.series.iter().map(|(name, values)| json!({"name": name, "values": values})).collect::<Vec<_>>(),
        })
    }
}

/// The table the cursor is in: its path and each row's cell texts.
pub fn cursor_table(s: &Session) -> Option<(Path, Vec<Vec<String>>)> {
    let (tp, _, _) = s.sel.focus.path.cell()?;
    let t = s.doc.table(s.sel.focus.story, &tp)?;
    let rows = t.rows.iter().map(|r| r.cells.iter().map(cell_text).collect()).collect();
    Some((tp, rows))
}

fn cell_text(c: &wordcraft_doc::Cell) -> String {
    let parts: Vec<String> = c.blocks.iter().filter_map(|b| b.as_para()).map(|p| p.plain_text()).collect();
    parts.join(" ").replace('\u{FFFC}', "").trim().to_string()
}

/// The cursor's table as tab-separated lines (at most [`MAX_TEXT_ROWS`]), for an AI prompt.
pub fn table_text(s: &Session) -> Option<String> {
    let (_, rows) = cursor_table(s)?;
    let lines: Vec<String> =
        rows.iter().take(MAX_TEXT_ROWS).map(|r| r.iter().map(|c| c.replace(['\t', '\n'], " ")).collect::<Vec<_>>().join("\t")).collect();
    Some(lines.join("\n"))
}

/// Chart data from a table's cell texts (see the crate docs); `by_rows`: each row is a series.
pub fn data_from_rows(rows: &[Vec<String>], by_rows: bool) -> Result<ChartData, String> {
    let rows: Vec<Vec<String>> = rows.iter().filter(|r| r.iter().any(|c| !c.trim().is_empty())).cloned().collect();
    let grid = if by_rows { transpose(&rows) } else { rows };
    let width = grid.iter().map(Vec::len).max().unwrap_or(0);
    if grid.is_empty() || width == 0 {
        return Err("the table is empty".into());
    }
    let num = |s: &str| parse_number(s, None);
    // With two or more columns the first holds the category labels.
    let first_value = usize::from(width >= 2);
    let header = grid.len() > 1 && grid[0].iter().skip(first_value).any(|c| !c.trim().is_empty() && num(c).is_none());
    let body = &grid[usize::from(header)..];
    let categories: Vec<String> = if width >= 2 {
        body.iter().map(|r| r.first().cloned().unwrap_or_default()).collect()
    } else {
        (1..=body.len()).map(|i| i.to_string()).collect()
    };
    let mut series = Vec::new();
    for c in first_value..width {
        let values: Vec<Option<f64>> = body.iter().map(|r| r.get(c).and_then(|v| num(v))).collect();
        if !values.iter().any(Option::is_some) {
            continue;
        }
        let named = if header { grid[0].get(c).map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) } else { None };
        let name = named.unwrap_or_else(|| format!("Series {}", series.len() + 1));
        series.push((name, values));
    }
    if series.is_empty() {
        return Err("the table has no numbers to chart".into());
    }
    Ok(ChartData { categories, series })
}

fn transpose(rows: &[Vec<String>]) -> Vec<Vec<String>> {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    (0..width).map(|c| rows.iter().map(|r| r.get(c).cloned().unwrap_or_default()).collect()).collect()
}

/// Inserts `insert.chart` with `params` on a new, empty line just under the table at `table`.
pub fn insert_after(s: &mut Session, table: &Path, params: &Value) -> CmdResult {
    let story = s.sel.focus.story;
    let mut next = table.clone();
    let Some(last) = next.0.last_mut() else { return Err(CmdError::Failed("no table here".into())) };
    *last += 1;
    if s.doc.para(story, &next).is_none() {
        return Err(CmdError::Failed("there's no line under the table to put the chart on: add one and try again".into()));
    }
    let at = Pos { story, path: next.clone(), off: 0 };
    s.sel = Selection { anchor: at.clone(), focus: at };
    // Break the line before its first character: the new, empty line is `next`.
    call(s, "text.newParagraph", &json!({}))?;
    let at = Pos { story, path: next, off: 0 };
    s.sel = Selection { anchor: at.clone(), focus: at };
    call(s, "insert.chart", params)
}

fn from_table(s: &mut Session, v: &Value) -> CmdResult {
    let (tp, rows) = cursor_table(s).ok_or_else(|| CmdError::Disabled("put the cursor in a table first".into()))?;
    let by_rows = match v.get("seriesIn").and_then(Value::as_str) {
        None | Some("columns") => false,
        Some("rows") => true,
        Some(other) => return Err(CmdError::Params(format!("`seriesIn`: columns or rows, not {other:?}"))),
    };
    let data = data_from_rows(&rows, by_rows).map_err(CmdError::Failed)?;
    let mut params = json!({"type": v.get("type").cloned().unwrap_or_else(|| json!("column")), "data": data.to_json()});
    if let Some(title) = v.get("title").filter(|t| !t.is_null()) {
        params["title"] = title.clone();
    }
    if data.series.len() == 1 {
        params["legend"] = json!("none");
    }
    let out = insert_after(s, &tp, &params)?;
    // With Track Changes on, the chart is a tracked insertion like typed text.
    if s.doc.settings.track_changes {
        wordcraft_engine::cmd::fork::mark_inserted(s)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use wordcraft_doc::chart::{ChartSpec, ChartType};
    use wordcraft_doc::para::InlineObject;

    use super::*;

    fn rows(t: &[&[&str]]) -> Vec<Vec<String>> {
        t.iter().map(|r| r.iter().map(|c| c.to_string()).collect()).collect()
    }

    #[test]
    fn header_row_names_series_and_first_column_labels_categories() {
        let d =
            data_from_rows(&rows(&[&["Month", "Sales", "Costs"], &["Jan", "$1,200", "900"], &["Feb", "1,500", ""], &["Mar", "(200)", "n/a"]]), false)
                .unwrap();
        assert_eq!(d.categories, ["Jan", "Feb", "Mar"]);
        assert_eq!(d.series[0], ("Sales".to_string(), vec![Some(1200.0), Some(1500.0), Some(-200.0)]));
        assert_eq!(d.series[1], ("Costs".to_string(), vec![Some(900.0), None, None]));
    }

    #[test]
    fn numeric_first_row_is_data_and_rows_can_be_series() {
        let d = data_from_rows(&rows(&[&["2023", "5"], &["2024", "7"]]), false).unwrap();
        assert_eq!(d.categories, ["2023", "2024"]);
        assert_eq!(d.series, [("Series 1".to_string(), vec![Some(5.0), Some(7.0)])]);
        let d = data_from_rows(&rows(&[&["", "Q1", "Q2"], &["North", "3", "4"], &["South", "5", "6"]]), true).unwrap();
        assert_eq!(d.categories, ["Q1", "Q2"]);
        assert_eq!(d.series.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["North", "South"]);
    }

    #[test]
    fn a_table_without_numbers_is_refused() {
        assert!(data_from_rows(&rows(&[&["Name", "Role"], &["Ann", "Chair"]]), false).is_err());
        assert!(data_from_rows(&[], false).is_err());
    }

    /// A session with "Intro" then a 3 × 3 table of sales then "After".
    fn session_with_table() -> (Session, Path) {
        let mut s = Session::new(wordcraft_doc::Document::from_text("Intro\nAfter"));
        s.run("insert.table", &json!({"rows": 3, "cols": 3})).unwrap();
        let (tp, _, _) = s.sel.focus.path.cell().expect("in the new table");
        let cells = [["Month", "Sales", "Costs"], ["Jan", "10", "4"], ["Feb", "12", "5"]];
        for (r, row) in cells.iter().enumerate() {
            for (c, text) in row.iter().enumerate() {
                let mut path = tp.clone();
                path.0.extend([r as u32, c as u32, 0]);
                let at = Pos { story: s.sel.focus.story, path, off: 0 };
                s.sel = Selection { anchor: at.clone(), focus: at };
                s.run("text.insert", &json!({"text": text})).unwrap();
            }
        }
        (s, tp)
    }

    fn charts(s: &Session) -> Vec<Arc<ChartSpec>> {
        let mut out = Vec::new();
        for path in s.doc.para_paths(wordcraft_doc::StoryRef::Body) {
            if let Some(p) = s.doc.para(wordcraft_doc::StoryRef::Body, &path) {
                for o in &p.objects {
                    if let InlineObject::Graphic { graphic, .. } = o
                        && let Some(c) = &graphic.chart
                    {
                        out.push(c.clone());
                    }
                }
            }
        }
        out
    }

    #[test]
    fn chart_from_table_goes_under_the_table_and_round_trips_through_docx() {
        register();
        let (mut s, tp) = session_with_table();
        let mut under = tp.clone();
        *under.0.last_mut().unwrap() += 1;
        let following = s.doc.para(s.sel.focus.story, &under).unwrap().plain_text();
        s.run("chart.fromTable", &json!({"type": "line", "title": "Sales"})).unwrap();
        let found = charts(&s);
        assert_eq!(found.len(), 1);
        let c = &found[0];
        assert_eq!(c.kind, ChartType::Line);
        assert_eq!(c.title.as_deref(), Some("Sales"));
        assert_eq!(c.categories, ["Jan", "Feb"]);
        assert_eq!(c.series.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Sales", "Costs"]);
        // On its own new line right under the table, before the line that followed it.
        let line = s.doc.para(s.sel.focus.story, &under).unwrap();
        assert_eq!(line.objects.len(), 1);
        *under.0.last_mut().unwrap() += 1;
        assert_eq!(s.doc.para(s.sel.focus.story, &under).unwrap().plain_text(), following);

        let dir = std::env::temp_dir().join(format!("wordcraft-charts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chart.docx");
        s.run("file.saveAs", &json!({"path": path.to_string_lossy()})).unwrap();
        let mut back = Session::new(wordcraft_doc::Document::from_text(""));
        back.run("file.open", &json!({"path": path.to_string_lossy()})).unwrap();
        let again = charts(&back);
        assert_eq!(again.len(), 1, "the chart is still a chart after reopening");
        assert_eq!(again[0].categories, c.categories);
        assert_eq!(
            again[0].series.iter().map(|x| x.values.clone()).collect::<Vec<_>>(),
            c.series.iter().map(|x| x.values.clone()).collect::<Vec<_>>()
        );
        assert_eq!(again[0].kind, ChartType::Line);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chart_from_table_needs_a_table_and_undoes_in_one_step() {
        register();
        let mut s = Session::new(wordcraft_doc::Document::from_text("No table here."));
        assert!(s.run("chart.fromTable", &json!({})).is_err());
        let (mut s, _) = session_with_table();
        let before = s.doc.para_paths(wordcraft_doc::StoryRef::Body).len();
        s.run("chart.fromTable", &json!({})).unwrap();
        s.run("edit.undo", &json!({})).unwrap();
        assert!(charts(&s).is_empty());
        assert_eq!(s.doc.para_paths(wordcraft_doc::StoryRef::Body).len(), before);
    }
}
