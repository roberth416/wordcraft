//! Signatures for the private build.
//!
//! - **Drawn** (`sign.draw`): strokes drawn with the mouse or a pen become a transparent PNG of
//!   ink, inserted as a picture. It can be saved (`<settings>/signatures/<name>.png`) and put
//!   in again later (`sign.insertSaved`).
//! - **Typed** (`sign.typed`): the name in a handwriting font.
//! - **Signature block** (`sign.block`): a line, the signer's name, title and today's date.
//! - **Lock as PDF** (`sign.lockPdf`): the document exported as a PDF that opens without a
//!   password but can't be changed, copied from or annotated, only printed and read aloud
//!   (AES-256, PDF 2.0 standard security). The owner password that would lift the
//!   restrictions is random and thrown away unless you give one, which is used once and never
//!   stored.
//!
//! A permission-locked PDF is not a cryptographic signature: it stops casual editing, and keeps
//! nothing in it that proves who signed. Services that do that (DocuSign, a certificate-based
//! PAdES signature) are a [`SignatureService`] each, added later without changing the rest.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use wordcraft_engine::cmd::fork::call;
use wordcraft_engine::{CmdError, CmdResult, CommandSpec, Selection, Session};

/// A signing service that sends a PDF out to be signed, for later: DocuSign or a PAdES
/// certificate signer implements this, and the Sign part lists it beside "Lock as PDF".
pub trait SignatureService: Send + Sync {
    /// Shown on its button ("DocuSign").
    fn name(&self) -> &str;
    /// Sends `pdf` to `signers` (name, email). Returns the service's id for the envelope.
    fn send(&self, pdf: &[u8], signers: &[(String, String)]) -> Result<String, String>;
}

/// Ink colour (dark blue), and how much larger strokes are drawn than placed, for smooth edges.
const INK: [u8; 3] = [0x1A, 0x23, 0x7E];
const SCALE: f32 = 3.0;

/// The `signatures/` folder in the settings folder.
pub fn signatures_dir() -> Option<PathBuf> {
    wordcraft_control_key::settings_dir().map(|d| d.join("signatures"))
}

/// Registers the `sign.*` commands for sessions made after this call.
pub fn install() {
    wordcraft_engine::cmd::fork::register(specs());
}

/// Strokes (lists of points) as a transparent PNG cropped to the ink, drawn with a `pen`-wide
/// nib. `None` when there is no ink.
pub fn render(strokes: &[Vec<[f32; 2]>], pen: f32) -> Option<(Vec<u8>, u32, u32)> {
    let points: Vec<[f32; 2]> = strokes.iter().flatten().copied().filter(|p| p[0].is_finite() && p[1].is_finite()).collect();
    if points.is_empty() {
        return None;
    }
    let pad = pen * 2.0;
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &points {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    let w = ((x1 - x0 + 2.0 * pad) * SCALE).ceil().clamp(1.0, 4000.0) as u32;
    let h = ((y1 - y0 + 2.0 * pad) * SCALE).ceil().clamp(1.0, 4000.0) as u32;
    let mut cover = vec![0f32; (w * h) as usize];
    let r = pen * SCALE / 2.0;
    let mut dab = |cx: f32, cy: f32| {
        let (minx, maxx) = (((cx - r - 1.0).floor().max(0.0)) as u32, ((cx + r + 1.0).ceil().min(w as f32 - 1.0)) as u32);
        let (miny, maxy) = (((cy - r - 1.0).floor().max(0.0)) as u32, ((cy + r + 1.0).ceil().min(h as f32 - 1.0)) as u32);
        for y in miny..=maxy {
            for x in minx..=maxx {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let a = (r + 0.5 - d).clamp(0.0, 1.0);
                let c = &mut cover[(y * w + x) as usize];
                *c = c.max(a);
            }
        }
    };
    let to_px = |p: [f32; 2]| ((p[0] - x0 + pad) * SCALE, (p[1] - y0 + pad) * SCALE);
    for stroke in strokes {
        let pts: Vec<(f32, f32)> = stroke.iter().copied().filter(|p| p[0].is_finite() && p[1].is_finite()).map(to_px).collect();
        if let Some(&(x, y)) = pts.first() {
            dab(x, y);
        }
        for pair in pts.windows(2) {
            let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
            let len = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
            let steps = (len / (r * 0.5).max(0.5)).ceil().max(1.0) as u32;
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                dab(ax + (bx - ax) * t, ay + (by - ay) * t);
            }
        }
    }
    let mut img = image::RgbaImage::new(w, h);
    for (i, px) in img.pixels_mut().enumerate() {
        *px = image::Rgba([INK[0], INK[1], INK[2], (cover[i] * 255.0).round() as u8]);
    }
    let png = wordcraft_geom::picture::encode_png(&image::DynamicImage::ImageRgba8(img)).ok()?;
    Some((png, w, h))
}

/// Today as `1 December 2026`.
fn today() -> String {
    let days = wordcraft_engine::cmd::now_unix().div_euclid(86_400) as i64;
    let (y, m, d) = craft_pdf::cos::civil_from_days(days);
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    format!("{d} {} {y}", MONTHS[(m as usize).saturating_sub(1).min(11)])
}

fn slug(name: &str) -> Result<String, CmdError> {
    let s: String = name.trim().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    if s.is_empty() || s.chars().count() > 60 { Err(CmdError::Params("`name`: 1–60 characters".into())) } else { Ok(s) }
}

// ---------------------------------------------------------------- permission-locked PDF

/// What a locked PDF still allows.
#[derive(Clone, Debug)]
pub struct LockOptions {
    pub allow_print: bool,
    pub allow_copy: bool,
    pub owner_password: Option<String>,
}

impl Default for LockOptions {
    fn default() -> Self {
        LockOptions { allow_print: true, allow_copy: false, owner_password: None }
    }
}

/// The permission flags (ISO 32000-2 table 22): the reserved bits set, then what's allowed.
/// Text extraction for accessibility (bit 10) is always on.
pub fn permission_bits(o: &LockOptions) -> i32 {
    let mut p: u32 = 0xFFFF_F0C0 | (1 << 9);
    if o.allow_print {
        p |= (1 << 2) | (1 << 11);
    }
    if o.allow_copy {
        p |= 1 << 4;
    }
    p as i32
}

/// `pdf` encrypted with no open password and the permissions in `o` (AES-256).
pub fn lock_pdf(pdf: Vec<u8>, o: &LockOptions) -> Result<Vec<u8>, String> {
    let mut doc = craft_pdf::cos::Document::open(Arc::new(pdf)).map_err(|e| format!("the exported PDF couldn't be read back: {e}"))?;
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("no randomness for the key: {e}"))?;
    let owner = match &o.owner_password {
        Some(p) if !p.is_empty() => p.clone(),
        _ => {
            let mut b = [0u8; 24];
            getrandom::fill(&mut b).map_err(|e| format!("no randomness for the password: {e}"))?;
            b.iter().map(|x| format!("{x:02x}")).collect()
        }
    };
    let params = craft_pdf::crypt::NewEncryption {
        algorithm: craft_pdf::crypt::Algorithm::Aes256,
        user_password: "",
        owner_password: &owner,
        permissions: permission_bits(o),
        encrypt_metadata: true,
        seed,
    };
    doc.set_encryption(&params).map_err(|e| format!("the PDF couldn't be locked: {e}"))?;
    craft_pdf::cos::write_full(&doc, &craft_pdf::cos::SaveOptions::default()).map_err(|e| format!("the locked PDF couldn't be written: {e}"))
}

// ---------------------------------------------------------------- commands

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("sign.draw", "Insert Drawn Signature", "Insert › Signature", draw_cmd)
            .params(r#"{"strokes": [[[x, y]]] (points in any units), "pen"?: width (default 2.5), "width"?: pt (placed width, default 180), "signer"?: string (alt text), "save"?: name (keep it for sign.insertSaved), "insert"?: bool (default true)}"#),
        CommandSpec::new("sign.typed", "Insert Typed Signature", "Insert › Signature", typed_cmd)
            .params(r#"{"name": string, "font"?: string (default a handwriting font), "size"?: pt (default 28)}"#),
        CommandSpec::new("sign.block", "Insert Signature Block", "Insert › Signature", block_cmd).params(r#"{"signer": string, "title"?: string, "date"?: bool (default true)}"#),
        CommandSpec::new("sign.saved", "Saved Signatures", "Insert › Signature", |_, _| Ok(json!({"signatures": saved_names()}))).pure(),
        CommandSpec::new("sign.insertSaved", "Insert Saved Signature", "Insert › Signature", insert_saved_cmd).params(r#"{"name": string, "width"?: pt}"#),
        CommandSpec::new("sign.removeSaved", "Delete Saved Signature", "Insert › Signature", remove_saved_cmd).pure().params(r#"{"name": string}"#),
        CommandSpec::new("sign.lockPdf", "Lock as PDF", "File › Export", lock_cmd)
            .pure()
            .params(r#"{"path": string, "allowPrint"?: bool (default true), "allowCopy"?: bool (default false), "ownerPassword"?: string (lifts the lock; used once, never stored; default: random and discarded)}"#),
    ]
}

/// The saved signatures' names.
pub fn saved_names() -> Vec<String> {
    let Some(dir) = signatures_dir() else { return Vec::new() };
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.path().file_name()?.to_str()?.strip_suffix(".png").map(str::to_string))
        .collect();
    names.sort();
    names
}

fn insert_png(s: &mut Session, path: &Path, width: f32, alt: &str) -> CmdResult {
    call(s, "insert.picture", &json!({"path": path.to_string_lossy(), "width": width, "alt": alt}))
}

fn draw_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let strokes: Vec<Vec<[f32; 2]>> = serde_json::from_value(v.get("strokes").cloned().unwrap_or(Value::Null))
        .map_err(|_| CmdError::Params("`strokes`: [[[x, y], …], …]".into()))?;
    if strokes.iter().map(Vec::len).sum::<usize>() > 50_000 {
        return Err(CmdError::Params("too many points".into()));
    }
    let pen = v.get("pen").and_then(Value::as_f64).unwrap_or(2.5).clamp(0.5, 20.0) as f32;
    let (png, _, _) = render(&strokes, pen).ok_or_else(|| CmdError::Params("there's no ink: draw the signature first".into()))?;
    let signer = v.get("signer").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let path = match v.get("save").and_then(Value::as_str) {
        Some(name) => {
            let dir = signatures_dir().ok_or_else(|| CmdError::Failed("there is no settings folder".into()))?;
            std::fs::create_dir_all(&dir).map_err(|e| CmdError::Failed(e.to_string()))?;
            dir.join(format!("{}.png", slug(name)?))
        }
        None => std::env::temp_dir().join(format!("wordcraft-signature-{}-{}.png", std::process::id(), wordcraft_engine::cmd::now_unix())),
    };
    std::fs::write(&path, &png).map_err(|e| CmdError::Failed(e.to_string()))?;
    let mut out = json!({"saved": v.get("save")});
    let result = if v.get("insert").and_then(Value::as_bool).unwrap_or(true) {
        let width = v.get("width").and_then(Value::as_f64).unwrap_or(180.0).clamp(36.0, 500.0) as f32;
        let alt = if signer.is_empty() { "Signature".to_string() } else { format!("Signature of {signer}") };
        insert_png(s, &path, width, &alt).map(|r| out["inserted"] = r)
    } else {
        Ok(())
    };
    if v.get("save").is_none() {
        let _ = std::fs::remove_file(&path);
    }
    result?;
    Ok(out)
}

fn saved_path(v: &Value) -> Result<PathBuf, CmdError> {
    let name = v.get("name").and_then(Value::as_str).ok_or_else(|| CmdError::Params("`name` is required".into()))?;
    let file = format!("{}.png", slug(name)?);
    signatures_dir()
        .map(|d| d.join(file))
        .filter(|p| p.is_file())
        .ok_or_else(|| CmdError::Params(format!("there's no saved signature called {name}")))
}

fn insert_saved_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let path = saved_path(v)?;
    let width = v.get("width").and_then(Value::as_f64).unwrap_or(180.0).clamp(36.0, 500.0) as f32;
    insert_png(s, &path, width, "Signature")
}

fn remove_saved_cmd(_: &mut Session, v: &Value) -> CmdResult {
    std::fs::remove_file(saved_path(v)?).map_err(|e| CmdError::Failed(e.to_string()))?;
    Ok(json!({"signatures": saved_names()}))
}

fn typed_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= 100)
        .ok_or_else(|| CmdError::Params("`name`: 1–100 characters".into()))?;
    let font = v.get("font").and_then(Value::as_str).unwrap_or("Snell Roundhand");
    let size = v.get("size").and_then(Value::as_f64).unwrap_or(28.0).clamp(8.0, 96.0);
    // Type it, select it, and give it the handwriting font.
    let start = s.sel.ordered().0;
    call(s, "text.insert", &json!({"text": name, "raw": true}))?;
    let end = s.sel.focus.clone();
    s.sel = Selection { anchor: start, focus: end.clone() };
    call(s, "format.font", &json!({"name": font}))?;
    call(s, "format.size", &json!({"size": size}))?;
    s.sel = Selection { anchor: end.clone(), focus: end };
    Ok(json!({"typed": name, "font": font}))
}

fn block_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let signer = v
        .get("signer")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| CmdError::Params("`signer` is required".into()))?;
    let mut lines = vec!["________________________________".to_string(), signer.to_string()];
    if let Some(title) = v.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) {
        lines.push(title.to_string());
    }
    if v.get("date").and_then(Value::as_bool).unwrap_or(true) {
        lines.push(format!("Date: {}", today()));
    }
    call(s, "text.insert", &json!({"text": lines.join("\n"), "paragraphs": true}))?;
    Ok(json!({"lines": lines}))
}

fn lock_cmd(s: &mut Session, v: &Value) -> CmdResult {
    let path = v.get("path").and_then(Value::as_str).ok_or_else(|| CmdError::Params("`path` is required".into()))?;
    let path = if path.to_ascii_lowercase().ends_with(".pdf") { path.to_string() } else { format!("{path}.pdf") };
    let o = LockOptions {
        allow_print: v.get("allowPrint").and_then(Value::as_bool).unwrap_or(true),
        allow_copy: v.get("allowCopy").and_then(Value::as_bool).unwrap_or(false),
        owner_password: v.get("ownerPassword").and_then(Value::as_str).map(str::to_string),
    };
    let tmp = std::env::temp_dir().join(format!("wordcraft-lock-{}-{}.pdf", std::process::id(), wordcraft_engine::cmd::now_unix()));
    call(s, "file.exportPdf", &json!({"path": tmp.to_string_lossy()}))?;
    let plain = std::fs::read(&tmp).map_err(|e| CmdError::Failed(e.to_string()));
    let _ = std::fs::remove_file(&tmp);
    let locked = lock_pdf(plain?, &o).map_err(CmdError::Failed)?;
    std::fs::write(&path, locked).map_err(|e| CmdError::Failed(format!("couldn't write {path}: {e}")))?;
    Ok(json!({"path": path, "print": o.allow_print, "copy": o.allow_copy, "edit": false}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(text: &str) -> Session {
        install();
        Session::new(wordcraft_doc::Document::from_text(text))
    }

    #[test]
    fn strokes_become_cropped_ink_and_go_in_as_a_picture() {
        let (png, w, h) = render(&[vec![[10.0, 10.0], [60.0, 30.0]], vec![[20.0, 40.0]]], 2.0).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert_eq!((w, h), (58 * 3, 38 * 3));
        assert!(render(&[], 2.0).is_none());
        let mut s = session("Signed: ");
        s.run("sign.draw", &json!({"strokes": [[[0, 0], [40, 10], [80, 0]]], "signer": "Ann"})).unwrap();
        let objects: usize = s
            .doc
            .para_paths(wordcraft_doc::StoryRef::Body)
            .iter()
            .filter_map(|p| s.doc.para(wordcraft_doc::StoryRef::Body, p))
            .map(|p| p.objects.len())
            .sum();
        assert_eq!(objects, 1);
    }

    #[test]
    fn typed_signature_and_block() {
        let mut s = session("");
        s.run("sign.typed", &json!({"name": "Ann Smith", "font": "Brush Script MT"})).unwrap();
        s.run("text.insert", &json!({"text": "\n"})).unwrap();
        s.run("sign.block", &json!({"signer": "Ann Smith", "title": "Director"})).unwrap();
        let text = s.doc.final_text(wordcraft_doc::StoryRef::Body);
        assert!(text.contains("Ann Smith") && text.contains("Director") && text.contains("Date: "), "{text}");
        let p = s.doc.para(wordcraft_doc::StoryRef::Body, &wordcraft_doc::Path(vec![0])).unwrap();
        assert_eq!(p.runs[0].props.font.as_deref(), Some("Brush Script MT"));
    }

    #[test]
    fn a_locked_pdf_opens_without_a_password_and_forbids_changes() {
        let mut s = session("Agreement. Signed by both parties.");
        let dir = std::env::temp_dir().join(format!("wc-sign-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("signed.pdf");
        s.run("sign.lockPdf", &json!({"path": out.to_string_lossy()})).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.starts_with(b"%PDF"));
        let doc = craft_pdf::cos::Document::open(Arc::new(bytes)).expect("opens with no password");
        let perms = doc.security().expect("encrypted").permissions();
        assert!(perms.print() && !perms.modify() && !perms.copy() && !perms.annotate());
        assert!(perms.extract_for_accessibility());
        let _ = std::fs::remove_dir_all(dir);
        let bits = permission_bits(&LockOptions { allow_print: false, allow_copy: true, owner_password: None }) as u32;
        assert_eq!(bits & 4, 0);
        assert_eq!(bits & 16, 16);
    }
}
