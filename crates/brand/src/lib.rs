//! Brand kits for the private build.
//!
//! A kit holds a brand's colours, its heading and body fonts, its logo and its house-style rules.
//!
//! - **Apply** (`brand.apply`) sets the document's theme colours and fonts from the kit, so
//!   headings, accents and every style that follows the theme change at once (one undo step).
//! - **Use for checking** (`brand.activate`) turns the kit's rules on: words to avoid, patterns,
//!   sentence length. They are underlined as you type, with the preferred wording as the fix,
//!   and `brand.check` lists every one in the document.
//! - **Logo** (`brand.insertLogo`) puts the logo at the cursor.
//!
//! Kits are kept in `brand.json` in the settings folder; a logo is copied into `brand/` there, so
//! the kit keeps working when the original file moves.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordcraft_doc::StoryRef;
use wordcraft_doc::props::Rgb;
use wordcraft_engine::cmd::fork::call;
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Session};
pub use wordcraft_proofing::rules::{Rule, RuleSet};

/// A kit's colours as `#RRGGBB`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Colors {
    /// Text (theme dark 1). Empty: the document's.
    pub dark: String,
    /// Background (theme light 1).
    pub light: String,
    /// Up to six accents, in order (headings and charts use the first ones).
    pub accents: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Fonts {
    pub heading: String,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrandKit {
    pub name: String,
    pub colors: Colors,
    pub fonts: Fonts,
    /// The logo, copied into the settings folder's `brand/`.
    pub logo: Option<PathBuf>,
    /// Logo width when inserted, in points (default 120).
    pub logo_width: Option<f32>,
    pub rules: RuleSet,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Kits {
    pub kits: Vec<BrandKit>,
    /// The kit whose rules are checked, by name.
    pub active: Option<String>,
}

impl Kits {
    pub fn file() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("brand.json"))
    }

    pub fn load() -> Self {
        Self::file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }

    pub fn get(&self, name: &str) -> Option<&BrandKit> {
        self.kits.iter().find(|k| k.name.eq_ignore_ascii_case(name))
    }
}

/// `#RRGGBB` (or `RRGGBB`, or `#RGB`) as a colour.
pub fn parse_color(s: &str) -> Option<Rgb> {
    let h = s.trim().trim_start_matches('#');
    let h: String = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_string() };
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some(Rgb(byte(0)?, byte(2)?, byte(4)?))
}

impl BrandKit {
    /// What's wrong with the kit, if anything: a name, readable colours, rules that compile.
    pub fn check(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err("a kit needs a name of 1–80 plain characters".into());
        }
        let colours = [&self.colors.dark, &self.colors.light].into_iter().chain(self.colors.accents.iter());
        for c in colours.filter(|c| !c.trim().is_empty()) {
            if parse_color(c).is_none() {
                return Err(format!("\"{c}\" isn't a colour: use #RRGGBB"));
            }
        }
        if self.colors.accents.len() > 6 {
            return Err("at most six accent colours".into());
        }
        wordcraft_proofing::rules::check(&self.rules)
    }
}

struct State {
    kits: Kits,
    /// Where to save (`None`: not saved, as in tests).
    path: Option<PathBuf>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let mut guard = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.as_mut().map(f)
}

/// Starts brand kits: `kits` as loaded, saved to `path` after every change; the active kit's
/// rules are checked from now on. Registers the `brand.*` commands for sessions made after this.
pub fn install(kits: Kits, path: Option<PathBuf>) {
    let rules = kits.active.as_deref().and_then(|n| kits.get(n)).map(|k| k.rules.clone());
    // A saved kit whose rules no longer compile just isn't checked.
    let _ = wordcraft_proofing::rules::install(rules.as_ref());
    *STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(State { kits, path });
    wordcraft_engine::cmd::fork::register(specs());
}

/// A copy of every kit.
pub fn kits() -> Kits {
    with_state(|st| st.kits.clone()).unwrap_or_default()
}

fn save(st: &State) -> Result<(), CmdError> {
    match &st.path {
        Some(p) => st.kits.save_to(p).map_err(|e| CmdError::Failed(format!("couldn't save the brand kits: {e}"))),
        None => Ok(()),
    }
}

fn change(f: impl FnOnce(&mut State) -> Result<(), CmdError>) -> CmdResult {
    with_state(|st| {
        f(st)?;
        save(st)
    })
    .unwrap_or_else(|| Err(CmdError::Failed("brand kits aren't set up in this program".into())))?;
    Ok(listing())
}

fn listing() -> Value {
    let k = kits();
    json!({"kits": k.kits, "active": k.active})
}

/// Copies `logo` into `brand/` beside the kits file, named after the kit. Returns the copy, or
/// the original when there is nowhere to copy to.
fn keep_logo(logo: &Path, kit: &str, path: Option<&Path>) -> Result<PathBuf, CmdError> {
    if !logo.is_file() {
        return Err(CmdError::Params(format!("there's no logo file at {}", logo.display())));
    }
    let ext = logo.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "gif", "bmp", "svg", "webp", "tif", "tiff", "emf", "wmf"].contains(&ext.as_str()) {
        return Err(CmdError::Params("the logo must be a picture (PNG, JPEG, SVG…)".into()));
    }
    let Some(dir) = path.and_then(Path::parent).map(|d| d.join("brand")) else { return Ok(logo.to_path_buf()) };
    if logo.starts_with(&dir) {
        return Ok(logo.to_path_buf());
    }
    let slug: String = kit.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    std::fs::create_dir_all(&dir).map_err(|e| CmdError::Failed(e.to_string()))?;
    let to = dir.join(format!("{slug}.{ext}"));
    std::fs::copy(logo, &to).map_err(|e| CmdError::Failed(format!("couldn't copy the logo: {e}")))?;
    Ok(to)
}

// ---------------------------------------------------------------- commands

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("brand.kits", "Brand Kits", "Design › Brand", |_, _| Ok(listing())).pure(),
        CommandSpec::new("brand.save", "Save Brand Kit", "Design › Brand", save_kit)
            .pure()
            .params(r##"{"kit": {"name": string, "colors"?: {"dark"?: "#RRGGBB", "light"?: "#RRGGBB", "accents"?: ["#RRGGBB" ×≤6]}, "fonts"?: {"heading"?: string, "body"?: string}, "logo"?: path (copied into the settings folder), "logoWidth"?: pt, "rules"?: {"rules": [{"find": string, "regex"?: bool, "instead"?: string, "message"?: string, "caseSensitive"?: bool}], "maxSentenceWords"?: n}}} (replaces the kit of that name)"##),
        CommandSpec::new("brand.remove", "Delete Brand Kit", "Design › Brand", remove).pure().params(r#"{"name": string}"#),
        CommandSpec::new("brand.activate", "Check House Style", "Design › Brand", activate)
            .pure()
            .params(r#"{"name": string|null} (the kit whose rules are underlined; null: none)"#),
        CommandSpec::new("brand.apply", "Apply Brand Kit", "Design › Brand", apply).params(r#"{"name": string} (theme colours and fonts; also checks its rules)"#),
        CommandSpec::new("brand.insertLogo", "Insert Logo", "Design › Brand", insert_logo).params(r#"{"name"?: string (default: the active kit)}"#),
        CommandSpec::new("brand.check", "House Style Report", "Design › Brand", check_cmd).pure(),
    ]
}

fn name_param(v: &Value) -> Result<String, CmdError> {
    v.get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .ok_or_else(|| CmdError::Params("`name` is required".into()))
}

fn save_kit(_: &mut Session, v: &Value) -> CmdResult {
    let raw = v.get("kit").cloned().ok_or_else(|| CmdError::Params("`kit` is required".into()))?;
    let mut kit: BrandKit = serde_json::from_value(raw).map_err(|e| CmdError::Params(format!("`kit`: {e}")))?;
    kit.name = kit.name.trim().to_string();
    kit.check().map_err(CmdError::Params)?;
    change(|st| {
        if let Some(logo) = kit.logo.take() {
            kit.logo = Some(keep_logo(&logo, &kit.name, st.path.as_deref())?);
        }
        if st.kits.active.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&kit.name)) {
            wordcraft_proofing::rules::install(Some(&kit.rules)).map_err(CmdError::Params)?;
        }
        match st.kits.kits.iter_mut().find(|k| k.name.eq_ignore_ascii_case(&kit.name)) {
            Some(old) => *old = kit,
            None => st.kits.kits.push(kit),
        }
        Ok(())
    })
}

fn remove(_: &mut Session, v: &Value) -> CmdResult {
    let name = name_param(v)?;
    change(|st| {
        let before = st.kits.kits.len();
        st.kits.kits.retain(|k| !k.name.eq_ignore_ascii_case(&name));
        if st.kits.kits.len() == before {
            return Err(CmdError::Params(format!("there's no kit called {name}")));
        }
        if st.kits.active.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&name)) {
            st.kits.active = None;
            let _ = wordcraft_proofing::rules::install(None);
        }
        Ok(())
    })
}

fn activate(s: &mut Session, v: &Value) -> CmdResult {
    let name = match v.get("name") {
        None | Some(Value::Null) => None,
        Some(_) => Some(name_param(v)?),
    };
    let out = change(|st| {
        let rules = match &name {
            Some(n) => Some(st.kits.get(n).ok_or_else(|| CmdError::Params(format!("there's no kit called {n}")))?.rules.clone()),
            None => None,
        };
        wordcraft_proofing::rules::install(rules.as_ref()).map_err(CmdError::Params)?;
        st.kits.active = name.as_ref().and_then(|n| st.kits.get(n)).map(|k| k.name.clone());
        Ok(())
    })?;
    s.relayout();
    Ok(out)
}

fn apply(s: &mut Session, v: &Value) -> CmdResult {
    let name = name_param(v)?;
    let kit = kits().get(&name).cloned().ok_or_else(|| CmdError::Params(format!("there's no kit called {name}")))?;
    // Theme colour slots: dark 1, light 1, dark 2, light 2, accents 1–6, hyperlink, followed.
    let mut theme = s.doc.settings.theme_colors.clone();
    let mut set = |i: usize, c: &str| {
        if let (Some(rgb), Some(slot)) = (parse_color(c), theme.get_mut(i)) {
            *slot = rgb;
        }
    };
    set(0, &kit.colors.dark);
    set(1, &kit.colors.light);
    for (i, c) in kit.colors.accents.iter().take(6).enumerate() {
        set(4 + i, c);
    }
    s.doc.settings.theme_colors = theme;
    s.doc.settings.theme_name = kit.name.clone();
    let (heading, body) = (kit.fonts.heading.trim(), kit.fonts.body.trim());
    if !heading.is_empty() || !body.is_empty() {
        let heading = if heading.is_empty() { body } else { heading };
        let mut params = json!({"heading": heading});
        if !body.is_empty() {
            params["body"] = json!(body);
        }
        call(s, "design.themeFonts", &params)?;
    }
    s.relayout();
    let mut out = activate(s, &json!({"name": kit.name}))?;
    out["applied"] = json!(kit.name);
    Ok(out)
}

fn insert_logo(s: &mut Session, v: &Value) -> CmdResult {
    let k = kits();
    let name = match v.get("name").and_then(Value::as_str) {
        Some(n) => n.to_string(),
        None => k.active.clone().ok_or_else(|| CmdError::Params("choose a kit: `name`, or use one for checking first".into()))?,
    };
    let kit = k.get(&name).ok_or_else(|| CmdError::Params(format!("there's no kit called {name}")))?;
    let logo = kit.logo.as_ref().ok_or_else(|| CmdError::Failed(format!("the {} kit has no logo", kit.name)))?;
    call(s, "insert.picture", &json!({"path": logo.to_string_lossy(), "width": kit.logo_width.unwrap_or(120.0), "alt": format!("{} logo", kit.name)}))
}

/// Every house-style issue in the body: paragraph number (as `edit.goto` counts), the words,
/// the message and the fix.
fn check_cmd(s: &mut Session, _: &Value) -> CmdResult {
    if !wordcraft_proofing::rules::active() {
        return Err(CmdError::Disabled("no house style is being checked: choose a brand kit with rules first".into()));
    }
    let mut found = Vec::new();
    for (n, path) in s.doc.para_paths(StoryRef::Body).iter().enumerate() {
        let Some(p) = s.doc.para(StoryRef::Body, path) else { continue };
        for i in wordcraft_proofing::rules::issues(&p.text, &[]) {
            if found.len() >= 500 {
                break;
            }
            found.push(
                json!({"paragraph": n + 1, "text": p.text.get(i.start..i.end).unwrap_or(""), "message": i.message, "fix": i.suggestions.first()}),
            );
        }
    }
    Ok(json!({"kit": kits().active, "issues": found}))
}

#[cfg(test)]
mod tests {
    use super::*;

    static TURN: Mutex<()> = Mutex::new(());

    fn acme() -> Value {
        json!({"kit": {
            "name": "Acme",
            "colors": {"dark": "#111111", "accents": ["#0055AA", "#F2A900"]},
            "fonts": {"heading": "Georgia", "body": "Arial"},
            "rules": {"rules": [{"find": "utilize", "instead": "use"}, {"find": "ACME corp", "caseSensitive": true, "message": "Write Acme Inc."}], "maxSentenceWords": 30}
        }})
    }

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let guard = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        install(Kits::default(), None);
        guard
    }

    #[test]
    fn a_kit_applies_colours_and_fonts_in_one_undo_step_and_checks_its_rules() {
        let _turn = fresh();
        let mut s = Session::new(wordcraft_doc::Document::from_text("We utilize ACME corp tools."));
        s.run("brand.save", &acme()).unwrap();
        s.run("brand.apply", &json!({"name": "acme"})).unwrap();
        assert_eq!(s.doc.settings.theme_colors[4], Rgb(0x00, 0x55, 0xAA));
        assert_eq!(s.doc.settings.theme_colors[0], Rgb(0x11, 0x11, 0x11));
        assert_eq!(kits().active.as_deref(), Some("Acme"));
        let report = s.run("brand.check", &json!({})).unwrap();
        let issues = report["issues"].as_array().unwrap();
        assert!(issues.iter().any(|i| i["text"] == "utilize" && i["fix"] == "use"), "{issues:?}");
        assert!(issues.iter().any(|i| i["text"] == "ACME corp" && i["message"] == "Write Acme Inc."));
        s.run("edit.undo", &json!({})).unwrap();
        assert_ne!(s.doc.settings.theme_colors[4], Rgb(0x00, 0x55, 0xAA), "one undo takes the theme back");
        s.run("brand.activate", &json!({"name": null})).unwrap();
        assert!(s.run("brand.check", &json!({})).is_err());
    }

    #[test]
    fn bad_kits_are_refused_and_kits_round_trip_through_their_file() {
        let _turn = fresh();
        let mut s = Session::new(wordcraft_doc::Document::from_text("x"));
        assert!(s.run("brand.save", &json!({"kit": {"name": "", "colors": {}}})).is_err());
        assert!(s.run("brand.save", &json!({"kit": {"name": "X", "colors": {"accents": ["blue"]}}})).is_err());
        assert!(s.run("brand.save", &json!({"kit": {"name": "X", "rules": {"rules": [{"find": "(", "regex": true}]}}})).is_err());
        s.run("brand.save", &acme()).unwrap();
        let dir = std::env::temp_dir().join(format!("wc-brand-{}", std::process::id()));
        let path = dir.join("brand.json");
        kits().save_to(&path).unwrap();
        let back: Kits = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, kits());
        let _ = std::fs::remove_dir_all(dir);
        s.run("brand.remove", &json!({"name": "Acme"})).unwrap();
        assert!(kits().kits.is_empty());
        assert_eq!(parse_color("#abc"), Some(Rgb(0xAA, 0xBB, 0xCC)));
    }
}
