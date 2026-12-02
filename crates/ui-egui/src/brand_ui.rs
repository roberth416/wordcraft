//! The Brand pane (private build): brand kits and house style, smart templates with their data
//! sources, and signatures with Lock as PDF. Design › Brand opens it (`ui.brand`).
//!
//! Its state lives here, not in the window, like dictation's. Every action is a command
//! (`brand.*`, `template.*`, `sign.*`), so scripts and agents can do the same. Keys for the
//! online data sources go from the masked fields straight to the keychain.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::layout_components::Row;
use craft::ui::notices::Notice;
use craft::ui::pickers::Select;
use craft::ui::sections::Section;
use craft::ui::text::TextField;
use egui::Ui;
use serde_json::{Value, json};
use wordcraft_brand::{BrandKit, Colors, Fonts, Rule, RuleSet};
use wordcraft_secrets::{Keychain, Secret, SecretStore};
use wordcraft_templates::{Source, Table};

use crate::WordApp;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Part {
    #[default]
    Kits,
    Templates,
    Sign,
}

/// The kit being edited, as text fields.
#[derive(Default)]
struct KitForm {
    name: String,
    dark: String,
    light: String,
    accents: String,
    heading: String,
    body: String,
    logo: String,
    rules: String,
    max_words: String,
}

impl KitForm {
    fn from_kit(k: &BrandKit) -> Self {
        KitForm {
            name: k.name.clone(),
            dark: k.colors.dark.clone(),
            light: k.colors.light.clone(),
            accents: k.colors.accents.join(", "),
            heading: k.fonts.heading.clone(),
            body: k.fonts.body.clone(),
            logo: k.logo.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            rules: rules_text(&k.rules.rules),
            max_words: k.rules.max_sentence_words.map(|n| n.to_string()).unwrap_or_default(),
        }
    }

    fn to_kit(&self) -> Result<BrandKit, String> {
        let max_sentence_words = match self.max_words.trim() {
            "" => None,
            n => Some(n.parse::<u32>().map_err(|_| tl!("The longest sentence must be a number of words.").to_owned())?),
        };
        Ok(BrandKit {
            name: self.name.trim().to_string(),
            colors: Colors {
                dark: self.dark.trim().to_string(),
                light: self.light.trim().to_string(),
                accents: self.accents.split([',', ' ']).map(str::trim).filter(|c| !c.is_empty()).map(str::to_string).collect(),
            },
            fonts: Fonts { heading: self.heading.trim().to_string(), body: self.body.trim().to_string() },
            logo: Some(self.logo.trim()).filter(|l| !l.is_empty()).map(std::path::PathBuf::from),
            logo_width: None,
            rules: RuleSet { rules: parse_rules(&self.rules), max_sentence_words },
        })
    }
}

/// Rules as the pane writes them, one per line: `avoid => instead # why`; `/pattern/` for a
/// regular expression; `instead` and `# why` optional.
fn parse_rules(text: &str) -> Vec<Rule> {
    text.lines()
        .filter_map(|line| {
            let (body, message) = match line.split_once(" # ") {
                Some((b, m)) => (b, m.trim().to_string()),
                None => (line, String::new()),
            };
            let (find, instead) = match body.split_once("=>") {
                Some((f, i)) => (f.trim(), Some(i.trim().to_string()).filter(|i| !i.is_empty())),
                None => (body.trim(), None),
            };
            if find.is_empty() {
                return None;
            }
            let (find, regex) = match find.strip_prefix('/').and_then(|f| f.strip_suffix('/')) {
                Some(p) => (p.to_string(), true),
                None => (find.to_string(), false),
            };
            Some(Rule { find, regex, instead, message, case_sensitive: false })
        })
        .collect()
}

fn rules_text(rules: &[Rule]) -> String {
    rules
        .iter()
        .map(|r| {
            let mut line = if r.regex { format!("/{}/", r.find) } else { r.find.clone() };
            if let Some(i) = &r.instead {
                line.push_str(&format!(" => {i}"));
            }
            if !r.message.is_empty() {
                line.push_str(&format!(" # {}", r.message));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
struct SourceForm {
    kind: String,
    path: String,
    spreadsheet: String,
    range: String,
    shop: String,
    shop_what: String,
    realm: String,
    qbo_what: String,
    sandbox: bool,
    save_name: String,
    /// A key being typed (masked): stored in the keychain, then wiped.
    key: wordcraft_engine::Password,
    key_for: String,
}

impl SourceForm {
    fn source(&self) -> Result<Source, String> {
        Ok(match self.kind.as_str() {
            "sheets" => Source::Sheets {
                spreadsheet: self.spreadsheet.trim().into(),
                range: if self.range.trim().is_empty() { "A1:Z1000".into() } else { self.range.trim().into() },
            },
            "shopify" => Source::Shopify {
                shop: self.shop.trim().into(),
                what: if self.shop_what.is_empty() { "orders".into() } else { self.shop_what.clone() },
            },
            "quickBooks" => Source::QuickBooks {
                realm: self.realm.trim().into(),
                what: if self.qbo_what.is_empty() { "Customer".into() } else { self.qbo_what.clone() },
                sandbox: self.sandbox,
            },
            _ => {
                if self.path.trim().is_empty() {
                    return Err(tl!("Type the CSV file's path.").to_owned());
                }
                Source::Csv { path: self.path.trim().into() }
            }
        })
    }
}

#[derive(Default)]
struct State {
    open: bool,
    part: Part,
    /// (is an error, text).
    status: Option<(bool, String)>,
    kit: KitForm,
    /// The kit picked in the list.
    picked: String,
    report: Vec<Value>,
    values: Vec<(String, String)>,
    source: SourceForm,
    loading: Option<Receiver<Result<Table, String>>>,
    loaded: Option<(usize, Vec<String>)>,
    strokes: Vec<Vec<[f32; 2]>>,
    signer: String,
    title: String,
    save_as: String,
    lock_path: String,
    allow_copy: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|c| f(c.borrow_mut().get_or_insert_with(State::default)))
}

/// Brand kits, smart templates and signatures: commands and saved settings, once per process.
pub fn install() {
    wordcraft_brand::install(wordcraft_brand::Kits::load(), wordcraft_brand::Kits::file());
    wordcraft_templates::install(wordcraft_templates::Sources::load(), wordcraft_templates::Sources::file(), std::sync::Arc::new(Keychain));
    wordcraft_sign::install();
}

pub fn is_open() -> bool {
    with(|st| st.open)
}

pub fn set_open(open: bool) {
    with(|st| st.open = open);
}

/// `ui.brand`: opens or closes the pane, or shows a part (`section`: kits, templates, sign).
pub fn command(_app: &mut WordApp, p: &Value) -> Result<Value, String> {
    with(|st| {
        if let Some(section) = p.get("section").and_then(Value::as_str) {
            st.part = match section {
                "kits" | "brand" => Part::Kits,
                "templates" => Part::Templates,
                "sign" => Part::Sign,
                other => return Err(format!("`section` must be kits, templates or sign, not {other:?}")),
            };
            st.open = true;
        }
        match p.get("value") {
            Some(Value::Bool(v)) => st.open = *v,
            Some(_) => return Err("`value` must be true or false".into()),
            None if p.get("section").is_none() => st.open = !st.open,
            None => {}
        }
        Ok(json!({"open": st.open}))
    })
}

fn report(st: &mut State, r: Result<Value, String>, ok: &str) {
    st.status = Some(match r {
        Ok(_) => (false, ok.to_owned()),
        Err(e) => (true, e),
    });
}

/// The pane's body.
pub fn pane(app: &mut WordApp, ui: &mut Ui) {
    let part = with(|st| st.part);
    Row::new().wrap(true).show(ui, |ui, _| {
        for (p, label) in [(Part::Kits, "Brand Kits"), (Part::Templates, "Templates"), (Part::Sign, "Sign")] {
            let label = if part == p { format!("• {}", tl!(label)) } else { tl!(label).to_owned() };
            if Button::new(label).show(ui).clicked() {
                with(|st| st.part = p);
            }
        }
    });
    match part {
        Part::Kits => kits(app, ui),
        Part::Templates => templates(app, ui),
        Part::Sign => sign(app, ui),
    }
    poll(app);
    if let Some((error, text)) = with(|st| st.status.clone()) {
        Notice::new(if error { Tone::Bad } else { Tone::Good }, text).show(ui);
    }
}

// ---------------------------------------------------------------- kits

fn kits(app: &mut WordApp, ui: &mut Ui) {
    let all = wordcraft_brand::kits();
    Text::new(
        tl!("A brand kit holds your colours, fonts, logo and house-style rules. Apply sets this document's theme; Check underlines words your house style avoids.")
            .to_owned(),
    )
    .show(ui);
    if !all.kits.is_empty() {
        let entries: Vec<Entry<String>> = all.kits.iter().map(|k| Entry::new(k.name.clone(), k.name.clone())).collect();
        let current =
            with(|st| if st.picked.is_empty() { all.active.clone().unwrap_or_else(|| all.kits[0].name.clone()) } else { st.picked.clone() });
        if let Some(picked) = Select::new(tl!("Kit:"), Bind::given(current.clone()), &entries).show(ui).value().cloned() {
            with(|st| st.picked = picked);
        }
        let name = with(|st| if st.picked.is_empty() { current.clone() } else { st.picked.clone() });
        let checking = all.active.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&name));
        let mut action: Option<(&str, Value, &str)> = None;
        Row::new().wrap(true).show(ui, |ui, _| {
            if Button::new(tl!("Apply to document").to_owned()).show(ui).clicked() {
                action = Some(("brand.apply", json!({"name": name}), tl!("Theme colours and fonts applied; house style is being checked.")));
            }
            let check_label = if checking { tl!("Stop checking") } else { tl!("Check house style") };
            if Button::new(check_label.to_owned()).show(ui).clicked() {
                let v = if checking { json!({"name": null}) } else { json!({"name": name}) };
                action = Some(("brand.activate", v, tl!("House-style checking updated.")));
            }
            if Button::new(tl!("Insert logo").to_owned()).show(ui).clicked() {
                action = Some(("brand.insertLogo", json!({"name": name}), tl!("Logo inserted.")));
            }
            if Button::new(tl!("Edit").to_owned()).show(ui).clicked()
                && let Some(k) = all.get(&name)
            {
                with(|st| st.kit = KitForm::from_kit(k));
            }
        });
        if let Some((id, v, ok)) = action {
            let r = app.run(id, v);
            with(|st| report(st, r, ok));
        }
        if checking && Button::new(tl!("List every house-style issue").to_owned()).show(ui).clicked() {
            let r = app.run("brand.check", json!({}));
            with(|st| match r {
                Ok(v) => {
                    st.report = v["issues"].as_array().cloned().unwrap_or_default();
                    st.status = Some((false, crate::i18n::fmt(tl!("{count} house-style issues."), &[("count", &st.report.len().to_string())])));
                }
                Err(e) => st.status = Some((true, e)),
            });
        }
        let issues = with(|st| st.report.clone());
        for i in issues.iter().take(30) {
            let line = crate::i18n::fmt(
                tl!("Paragraph {n}: \"{text}\". {message}"),
                &[("n", &i["paragraph"].to_string()), ("text", i["text"].as_str().unwrap_or("")), ("message", i["message"].as_str().unwrap_or(""))],
            );
            Text::new(line).show(ui);
        }
    }
    Section::fixed(tl!("New or edited kit").to_owned()).show(ui, |ui, _| kit_form(app, ui));
}

fn kit_form(app: &mut WordApp, ui: &mut Ui) {
    let mut form = with(|st| std::mem::take(&mut st.kit));
    TextField::new(tl!("Name"), Bind::bound(&mut form.name)).show(ui);
    TextField::new(tl!("Text colour"), Bind::bound(&mut form.dark)).placeholder(tl!("#1A1A1A").to_owned()).show(ui);
    TextField::new(tl!("Background colour"), Bind::bound(&mut form.light)).placeholder(tl!("#FFFFFF").to_owned()).show(ui);
    TextField::new(tl!("Accent colours"), Bind::bound(&mut form.accents)).placeholder(tl!("#0055AA, #F2A900").to_owned()).show(ui);
    TextField::new(tl!("Heading font"), Bind::bound(&mut form.heading)).show(ui);
    TextField::new(tl!("Body font"), Bind::bound(&mut form.body)).show(ui);
    TextField::new(tl!("Logo file"), Bind::bound(&mut form.logo)).placeholder(tl!("Path to a PNG, JPEG or SVG").to_owned()).show(ui);
    TextField::new(tl!("House-style rules"), Bind::bound(&mut form.rules))
        .lines(4)
        .max_lines(12)
        .placeholder(tl!("One per line: utilize => use   /\\d+ percent/ => % # Use the sign").to_owned())
        .show(ui);
    TextField::new(tl!("Longest sentence (words)"), Bind::bound(&mut form.max_words)).show(ui);
    let exists = wordcraft_brand::kits().get(form.name.trim()).is_some();
    let mut save = false;
    let mut delete = false;
    Row::new().wrap(true).show(ui, |ui, _| {
        save = Button::new(tl!("Save kit").to_owned()).enabled(!form.name.trim().is_empty()).show(ui).clicked();
        delete = exists && Button::new(tl!("Delete kit").to_owned()).show(ui).clicked();
    });
    if save {
        let r = form.to_kit().and_then(|k| app.run("brand.save", json!({"kit": k})));
        with(|st| report(st, r, tl!("Kit saved.")));
    }
    if delete {
        let r = app.run("brand.remove", json!({"name": form.name.trim()}));
        form = KitForm::default();
        with(|st| report(st, r, tl!("Kit deleted.")));
    }
    with(|st| st.kit = form);
}

// ---------------------------------------------------------------- templates

fn templates(app: &mut WordApp, ui: &mut Ui) {
    Text::new(
        tl!("Write {{Field name}} where a value goes. Fill it now by hand, or load data and use Mailings › Preview Results and Finish & Merge for one copy per row.")
            .to_owned(),
    )
    .show(ui);
    let fields = wordcraft_templates::field_names(&app.session);
    if fields.is_empty() {
        Text::new(tl!("This document has no {{placeholders}} yet.").to_owned()).show(ui);
    } else {
        Section::fixed(tl!("Fill now").to_owned()).show(ui, |ui, _| {
            let mut values = with(|st| std::mem::take(&mut st.values));
            values.retain(|(k, _)| fields.contains(k));
            for f in &fields {
                if !values.iter().any(|(k, _)| k == f) {
                    values.push((f.clone(), String::new()));
                }
            }
            for (k, v) in values.iter_mut() {
                TextField::new(k.clone(), Bind::bound(v)).show(ui);
            }
            let mut fill = false;
            let mut convert = false;
            Row::new().wrap(true).show(ui, |ui, _| {
                fill = Button::new(tl!("Fill").to_owned()).show(ui).clicked();
                convert = Button::new(tl!("Turn into merge fields").to_owned()).show(ui).clicked();
            });
            if fill {
                let map: serde_json::Map<String, Value> = values.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.clone(), json!(v))).collect();
                let r = app.run("template.fill", json!({"values": map}));
                with(|st| report(st, r, tl!("Filled. One Undo puts the placeholders back.")));
            }
            if convert {
                let r = app.run("template.convert", json!({}));
                with(|st| report(st, r, tl!("The placeholders are merge fields now.")));
            }
            with(|st| st.values = values);
        });
    }
    Section::fixed(tl!("Data for a mail merge").to_owned()).show(ui, |ui, _| source_form(app, ui));
}

fn source_form(app: &mut WordApp, ui: &mut Ui) {
    let mut f = with(|st| std::mem::take(&mut st.source));
    if f.kind.is_empty() {
        f.kind = "csv".into();
    }
    let kinds = [("csv", tl!("CSV file")), ("sheets", tl!("Google Sheets")), ("shopify", tl!("Shopify")), ("quickBooks", tl!("QuickBooks"))];
    let entries: Vec<Entry<String>> = kinds.iter().map(|(k, l)| Entry::new((*k).to_string(), (*l).to_string())).collect();
    if let Some(k) = Select::new(tl!("Source:"), Bind::given(f.kind.clone()), &entries).show(ui).value().cloned() {
        f.kind = k;
    }
    let key_id: Option<String> = match f.kind.as_str() {
        "sheets" => {
            TextField::new(tl!("Spreadsheet id"), Bind::bound(&mut f.spreadsheet))
                .placeholder(tl!("From its address: /d/<id>/edit").to_owned())
                .show(ui);
            TextField::new(tl!("Range"), Bind::bound(&mut f.range)).placeholder("Sheet1!A1:Z1000".to_owned()).show(ui);
            Text::new(tl!("Needs a Google Cloud API key with the Sheets API on, and the sheet shared as anyone with the link can view.").to_owned())
                .show(ui);
            Some(wordcraft_templates::sources::SHEETS_KEY.into())
        }
        "shopify" => {
            TextField::new(tl!("Shop"), Bind::bound(&mut f.shop)).placeholder("my-store.myshopify.com".to_owned()).show(ui);
            let what: Vec<Entry<String>> =
                ["orders", "products", "customers"].iter().map(|w| Entry::new((*w).to_string(), tl!(w).to_owned())).collect();
            let cur = if f.shop_what.is_empty() { "orders".to_string() } else { f.shop_what.clone() };
            if let Some(w) = Select::new(tl!("Data:"), Bind::given(cur), &what).show(ui).value().cloned() {
                f.shop_what = w;
            }
            Text::new(
                tl!("Needs a custom app's Admin API access token (Shopify admin › Apps › Develop apps), with read access to what you load.")
                    .to_owned(),
            )
            .show(ui);
            Some(wordcraft_templates::sources::shopify_key(&f.shop))
        }
        "quickBooks" => {
            TextField::new(tl!("Company id"), Bind::bound(&mut f.realm)).show(ui);
            let what: Vec<Entry<String>> =
                wordcraft_templates::sources::QBO_ENTITIES.iter().map(|w| Entry::new((*w).to_string(), tl!(w).to_owned())).collect();
            let cur = if f.qbo_what.is_empty() { "Customer".to_string() } else { f.qbo_what.clone() };
            if let Some(w) = Select::new(tl!("Data:"), Bind::given(cur), &what).show(ui).value().cloned() {
                f.qbo_what = w;
            }
            let sandbox = if f.sandbox { tl!("Sandbox company: on") } else { tl!("Sandbox company: off") };
            if Button::new(sandbox.to_owned()).show(ui).clicked() {
                f.sandbox = !f.sandbox;
            }
            Text::new(
                tl!("Needs your Intuit developer app's client id and secret, and a refresh token for the company (from Intuit's OAuth Playground). Store each below.")
                    .to_owned(),
            )
            .show(ui);
            let picks = [
                (wordcraft_templates::sources::QBO_CLIENT_ID.to_string(), tl!("Client id")),
                (wordcraft_templates::sources::QBO_CLIENT_SECRET.to_string(), tl!("Client secret")),
                (wordcraft_templates::sources::qbo_refresh(&f.realm), tl!("Refresh token")),
            ];
            let entries: Vec<Entry<String>> = picks.iter().map(|(id, l)| Entry::new(id.clone(), (*l).to_string())).collect();
            let cur = if picks.iter().any(|(id, _)| *id == f.key_for) { f.key_for.clone() } else { picks[0].0.clone() };
            f.key_for = Select::new(tl!("Key:"), Bind::given(cur.clone()), &entries).show(ui).value().cloned().unwrap_or(cur);
            Some(f.key_for.clone())
        }
        _ => {
            TextField::new(tl!("CSV file"), Bind::bound(&mut f.path)).placeholder(tl!("Path to a .csv file").to_owned()).show(ui);
            None
        }
    };
    if let Some(id) = key_id {
        let stored = Keychain.has(&id);
        let label = if stored { tl!("Key (stored; type to replace)") } else { tl!("Key") };
        TextField::new(label, Bind::bound(f.key.as_mut_string())).masked().show(ui);
        if !f.key.is_empty() && Button::new(tl!("Store key").to_owned()).show(ui).clicked() {
            let secret = Secret::new(f.key.as_str());
            f.key = wordcraft_engine::Password::default();
            let r = Keychain.set(&id, &secret).map(|()| Value::Null).map_err(|e| e.to_string());
            with(|st| report(st, r, tl!("Key stored in the keychain.")));
        }
    }
    let loading = with(|st| st.loading.is_some());
    let mut load = false;
    let mut save = false;
    Row::new().wrap(true).show(ui, |ui, _| {
        let label = if loading { tl!("Loading…") } else { tl!("Load data") };
        load = Button::new(label.to_owned()).enabled(!loading).show(ui).clicked();
    });
    TextField::new(tl!("Save this source as"), Bind::bound(&mut f.save_name)).show(ui);
    Row::new().show(ui, |ui, _| save = Button::new(tl!("Save source").to_owned()).enabled(!f.save_name.trim().is_empty()).show(ui).clicked());
    match f.source() {
        Ok(source) if load => start_load(source),
        Ok(source) if save => {
            let r = app.run("template.saveSource", json!({"name": f.save_name.trim(), "source": source}));
            with(|st| report(st, r, tl!("Source saved (keys stay in the keychain).")));
        }
        Err(e) if load || save => with(|st| st.status = Some((true, e))),
        _ => {}
    }
    for s in wordcraft_templates::saved() {
        let mut go = false;
        Row::new().wrap(true).show(ui, |ui, _| {
            Text::new(format!("{}: {}", s.name, s.source.label())).show(ui);
            go = Button::new(tl!("Load").to_owned()).enabled(!loading).show(ui).clicked();
        });
        if go {
            start_load(s.source.clone());
        }
    }
    if let Some((rows, unmatched)) = with(|st| st.loaded.clone()) {
        Text::new(crate::i18n::fmt(tl!("{rows} rows loaded as the mail merge's recipients."), &[("rows", &rows.to_string())])).show(ui);
        if !unmatched.is_empty() {
            Notice::new(Tone::Warn, crate::i18n::fmt(tl!("No column for: {fields}"), &[("fields", &unmatched.join(", "))])).show(ui);
        }
    }
    with(|st| st.source = f);
}

fn start_load(source: Source) {
    let (tx, rx) = channel();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let spawned = std::thread::Builder::new().name("wordcraft-template-data".into()).spawn(move || {
            let _ = tx.send(wordcraft_templates::read_source(&source));
        });
        if spawned.is_err() {
            return with(|st| st.status = Some((true, tl!("Couldn't start loading.").to_owned())));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = tx.send(wordcraft_templates::read_source(&source));
    }
    with(|st| {
        st.loading = Some(rx);
        st.status = None;
    });
}

fn poll(app: &mut WordApp) {
    let done = with(|st| {
        let rx = st.loading.as_ref()?;
        match rx.try_recv() {
            Ok(r) => {
                st.loading = None;
                Some(r)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                st.loading = None;
                Some(Err(tl!("Loading stopped unexpectedly.").to_owned()))
            }
        }
    });
    let Some(result) = done else { return };
    let r = result.and_then(|t| app.run("template.useTable", json!({"columns": t.columns, "rows": t.rows})));
    with(|st| match r {
        Ok(v) => {
            let unmatched = v["placeholdersWithoutColumn"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            st.loaded = Some((v["rows"].as_u64().unwrap_or(0) as usize, unmatched));
            st.status = Some((false, tl!("Data loaded. Use Mailings › Preview Results, then Finish & Merge.").to_owned()));
        }
        Err(e) => st.status = Some((true, e)),
    });
}

// ---------------------------------------------------------------- sign

fn sign(app: &mut WordApp, ui: &mut Ui) {
    Text::new(tl!("Draw your signature below with the mouse or a pen, or type it. It goes in at the cursor.").to_owned()).show(ui);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width().min(360.0), 140.0), egui::Sense::drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    painter.rect_stroke(rect, 4.0, ui.visuals().widgets.noninteractive.bg_stroke, egui::StrokeKind::Inside);
    with(|st| {
        if resp.drag_started() {
            st.strokes.push(Vec::new());
        }
        if (resp.dragged() || resp.drag_started())
            && let Some(p) = resp.interact_pointer_pos()
            && let Some(stroke) = st.strokes.last_mut()
        {
            let at = [p.x - rect.min.x, p.y - rect.min.y];
            if stroke.last() != Some(&at) {
                stroke.push(at);
            }
        }
        let ink = egui::Stroke::new(2.5, egui::Color32::from_rgb(0x1A, 0x23, 0x7E));
        for s in &st.strokes {
            let pts: Vec<egui::Pos2> = s.iter().map(|p| egui::pos2(rect.min.x + p[0], rect.min.y + p[1])).collect();
            if pts.len() == 1 {
                painter.circle_filled(pts[0], 1.25, ink.color);
            } else {
                painter.add(egui::Shape::line(pts, ink));
            }
        }
    });
    let mut form = with(|st| (std::mem::take(&mut st.signer), std::mem::take(&mut st.title), std::mem::take(&mut st.save_as)));
    TextField::new(tl!("Signer's name"), Bind::bound(&mut form.0)).show(ui);
    TextField::new(tl!("Title"), Bind::bound(&mut form.1)).show(ui);
    TextField::new(tl!("Keep drawn signature as"), Bind::bound(&mut form.2)).placeholder(tl!("A name, to use it again").to_owned()).show(ui);
    let has_ink = with(|st| st.strokes.iter().any(|s| !s.is_empty()));
    let mut action: Option<(&str, Value, &str)> = None;
    let mut clear = false;
    Row::new().wrap(true).show(ui, |ui, _| {
        if Button::new(tl!("Insert drawn signature").to_owned()).enabled(has_ink).show(ui).clicked() {
            let strokes = with(|st| st.strokes.clone());
            let mut v = json!({"strokes": strokes, "signer": form.0.trim()});
            if !form.2.trim().is_empty() {
                v["save"] = json!(form.2.trim());
            }
            action = Some(("sign.draw", v, tl!("Signature inserted.")));
            clear = true;
        }
        if Button::new(tl!("Clear").to_owned()).enabled(has_ink).show(ui).clicked() {
            clear = true;
        }
        if Button::new(tl!("Insert typed signature").to_owned()).enabled(!form.0.trim().is_empty()).show(ui).clicked() {
            action = Some(("sign.typed", json!({"name": form.0.trim()}), tl!("Typed signature inserted.")));
        }
        if Button::new(tl!("Insert signature block").to_owned()).enabled(!form.0.trim().is_empty()).show(ui).clicked() {
            action = Some(("sign.block", json!({"signer": form.0.trim(), "title": form.1.trim()}), tl!("Signature block inserted.")));
        }
    });
    for name in wordcraft_sign::saved_names() {
        Row::new().wrap(true).show(ui, |ui, _| {
            Text::new(name.clone()).show(ui);
            if Button::new(tl!("Insert").to_owned()).show(ui).clicked() {
                action = Some(("sign.insertSaved", json!({"name": name}), tl!("Signature inserted.")));
            }
            if Button::new(tl!("Delete").to_owned()).show(ui).clicked() {
                action = Some(("sign.removeSaved", json!({"name": name}), tl!("Saved signature deleted.")));
            }
        });
    }
    if let Some((id, v, ok)) = action {
        let r = app.run(id, v);
        with(|st| report(st, r, ok));
    }
    with(|st| {
        (st.signer, st.title, st.save_as) = form;
        if clear {
            st.strokes.clear();
        }
    });
    Section::fixed(tl!("Lock as PDF").to_owned()).show(ui, |ui, _| lock_form(app, ui));
}

fn lock_form(app: &mut WordApp, ui: &mut Ui) {
    Text::new(
        tl!("Exports a PDF that opens without a password but can't be edited, copied from or annotated; printing stays allowed. It isn't a digital signature: keep the document to make changes.")
            .to_owned(),
    )
    .show(ui);
    let mut path = with(|st| std::mem::take(&mut st.lock_path));
    // Empty: beside the document, or Documents/Signed.pdf (worked out when locking).
    let default_path = || {
        let base = app.session.path.as_ref().map(|p| p.with_extension("pdf"));
        let home = std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join("Documents").join("Signed.pdf"));
        base.or(home).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    };
    TextField::new(tl!("Save to"), Bind::bound(&mut path)).placeholder(tl!("Beside the document, or Documents › Signed.pdf").to_owned()).show(ui);
    let allow_copy = with(|st| st.allow_copy);
    let mut lock = false;
    let mut flip = false;
    Row::new().wrap(true).show(ui, |ui, _| {
        let copy = if allow_copy { tl!("Copying text: allowed") } else { tl!("Copying text: not allowed") };
        flip = Button::new(copy.to_owned()).show(ui).clicked();
        lock = Button::new(tl!("Lock as PDF").to_owned()).show(ui).clicked();
    });
    if flip {
        with(|st| st.allow_copy = !st.allow_copy);
    }
    if lock {
        let target = if path.trim().is_empty() { default_path() } else { path.trim().to_string() };
        let r = app.run("sign.lockPdf", json!({"path": target, "allowCopy": allow_copy}));
        with(|st| match r {
            Ok(v) => st.status = Some((false, crate::i18n::fmt(tl!("Locked PDF saved: {path}"), &[("path", v["path"].as_str().unwrap_or(""))]))),
            Err(e) => st.status = Some((true, e)),
        });
    }
    with(|st| st.lock_path = path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_text_round_trips() {
        let text = "utilize => use\n/\\d+ percent/ => % # Use the sign\nsynergy";
        let rules = parse_rules(text);
        assert_eq!(rules.len(), 3);
        assert!(rules[1].regex && rules[1].instead.as_deref() == Some("%") && rules[1].message == "Use the sign");
        assert_eq!(rules[2].instead, None);
        assert_eq!(rules_text(&rules), text);
    }

    #[test]
    fn the_pane_opens_by_section_and_its_commands_are_registered() {
        crate::ai_ui::install();
        let mut app = WordApp::new(wordcraft_engine::Session::new(wordcraft_doc::Document::from_text("Hi {{Name}}")), crate::Services::default());
        app.run("ui.brand", json!({"section": "templates"})).unwrap();
        assert!(is_open());
        for id in ["brand.apply", "template.fill", "sign.lockPdf"] {
            assert!(app.session.registry.get(id).is_some(), "{id}");
        }
        app.run("ui.brand", json!({"value": false})).unwrap();
        assert!(!is_open());
    }
}
