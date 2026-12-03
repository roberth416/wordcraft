//! Data sources for smart templates: where a template's values come from.
//!
//! Every source gives a [`Table`]: column names and rows of text. The online ones read keys
//! from the keychain (never from the source settings, which are saved in `templates.json`):
//!
//! | Source | Settings | Keychain |
//! | --- | --- | --- |
//! | CSV | a file | |
//! | Google Sheets | spreadsheet id, range (`Sheet1!A1:Z500`) | `templates.sheets.key`: an API key; the sheet shared "anyone with the link" |
//! | Shopify | shop (`name.myshopify.com`), what (orders, products, customers) | `templates.shopify.<shop>`: a custom app's Admin API access token |
//! | QuickBooks | company (realm) id, what (Customer, Invoice, Item…), sandbox | `templates.quickbooks.clientId`, `…clientSecret`, `…refresh.<realm>` |
//!
//! Values typed by hand need no source: `template.fill` takes them directly. Adding a source is
//! one more [`Source`] variant and its fetch; nothing else changes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordcraft_secrets::{Secret, SecretStore};

/// Rows of text under named columns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// Row `i` as (column, value) pairs.
    pub fn record(&self, i: usize) -> Option<Vec<(String, String)>> {
        let row = self.rows.get(i)?;
        Some(self.columns.iter().cloned().zip(row.iter().cloned().chain(std::iter::repeat(String::new()))).collect())
    }
}

/// The most rows read from any source.
pub const MAX_ROWS: usize = 5000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Source {
    Csv {
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    Sheets {
        spreadsheet: String,
        #[serde(default = "default_range")]
        range: String,
    },
    Shopify {
        shop: String,
        #[serde(default = "default_shopify")]
        what: String,
    },
    #[serde(rename_all = "camelCase")]
    QuickBooks {
        realm: String,
        #[serde(default = "default_qbo")]
        what: String,
        #[serde(default)]
        sandbox: bool,
    },
}

fn default_range() -> String {
    "A1:Z1000".into()
}
fn default_shopify() -> String {
    "orders".into()
}
fn default_qbo() -> String {
    "Customer".into()
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::Csv { path } => format!("CSV: {path}"),
            Source::Sheets { spreadsheet, range } => format!("Google Sheets: {spreadsheet} {range}"),
            Source::Shopify { shop, what } => format!("Shopify: {shop} {what}"),
            Source::QuickBooks { realm, what, .. } => format!("QuickBooks: {realm} {what}"),
        }
    }

    /// The keychain entries this source needs.
    pub fn key_ids(&self) -> Vec<String> {
        match self {
            Source::Csv { .. } => Vec::new(),
            Source::Sheets { .. } => vec![SHEETS_KEY.into()],
            Source::Shopify { shop, .. } => vec![shopify_key(shop)],
            Source::QuickBooks { realm, .. } => vec![QBO_CLIENT_ID.into(), QBO_CLIENT_SECRET.into(), qbo_refresh(realm)],
        }
    }
}

pub const SHEETS_KEY: &str = "templates.sheets.key";
pub const QBO_CLIENT_ID: &str = "templates.quickbooks.clientId";
pub const QBO_CLIENT_SECRET: &str = "templates.quickbooks.clientSecret";

pub fn shopify_key(shop: &str) -> String {
    format!("templates.shopify.{}", shop.trim().to_ascii_lowercase())
}

pub fn qbo_refresh(realm: &str) -> String {
    format!("templates.quickbooks.refresh.{}", realm.trim())
}

/// Reads `source` (blocking: the online ones go over the network).
pub fn fetch(source: &Source, secrets: &dyn SecretStore) -> Result<Table, String> {
    match source {
        Source::Csv { path } => {
            let bytes = std::fs::read(path).map_err(|e| format!("couldn't read {path}: {e}"))?;
            let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
            Ok(parse_csv(&text))
        }
        #[cfg(not(target_arch = "wasm32"))]
        online => net::fetch(online, secrets),
        #[cfg(target_arch = "wasm32")]
        _ => {
            let _ = secrets;
            Err("online data sources aren't available in the web version".into())
        }
    }
}

fn key(secrets: &dyn SecretStore, id: &str, what: &str) -> Result<Secret, String> {
    secrets
        .get(id)
        .map_err(|e| e.to_string())?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{what} isn't stored yet: add it in the Brand pane's Templates part"))
}

/// RFC 4180 CSV: quoted fields with commas, quotes (`""`) and line breaks; the first row names
/// the columns. A `;` file (Excel in many locales) is read too.
pub fn parse_csv(text: &str) -> Table {
    let first_line = text.lines().next().unwrap_or("");
    let sep = if first_line.matches(';').count() > first_line.matches(',').count() { ';' } else { ',' };
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            c if c == sep => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                if rows.len() > MAX_ROWS {
                    break;
                }
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| r.iter().any(|f| !f.trim().is_empty()));
    let mut rows = rows.into_iter();
    let columns: Vec<String> = rows.next().unwrap_or_default().into_iter().map(|c| c.trim().to_string()).collect();
    Table { columns, rows: rows.take(MAX_ROWS).collect() }
}

/// Rows of JSON objects as a table: nested objects flattened as `a.b`, lists left out, columns
/// in the order first seen.
pub fn flatten(objects: &[Value]) -> Table {
    fn walk(prefix: &str, v: &Value, out: &mut Vec<(String, String)>) {
        match v {
            Value::Object(map) => {
                for (k, x) in map {
                    let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    walk(&key, x, out);
                }
            }
            Value::Array(_) | Value::Null => {}
            Value::String(s) => out.push((prefix.to_string(), s.clone())),
            other => out.push((prefix.to_string(), other.to_string())),
        }
    }
    let mut columns: Vec<String> = Vec::new();
    let mut records = Vec::new();
    for o in objects.iter().take(MAX_ROWS) {
        let mut pairs = Vec::new();
        walk("", o, &mut pairs);
        for (k, _) in &pairs {
            if !columns.contains(k) {
                columns.push(k.clone());
            }
        }
        records.push(pairs);
    }
    let rows = records
        .into_iter()
        .map(|pairs| columns.iter().map(|c| pairs.iter().find(|(k, _)| k == c).map(|(_, v)| v.clone()).unwrap_or_default()).collect())
        .collect();
    Table { columns, rows }
}

/// Google Sheets' `values` answer as a table (first row: column names).
pub fn parse_sheets(v: &Value) -> Table {
    let mut rows = v.get("values").and_then(Value::as_array).cloned().unwrap_or_default().into_iter().map(|r| {
        r.as_array()
            .map(|cells| cells.iter().map(|c| c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string())).collect::<Vec<String>>())
            .unwrap_or_default()
    });
    let columns = rows.next().unwrap_or_default();
    Table { columns, rows: rows.take(MAX_ROWS).collect() }
}

/// The GraphQL query for Shopify `what`.
pub fn shopify_query(what: &str) -> Result<&'static str, String> {
    Ok(match what {
        "orders" => {
            "{ orders(first: 100, sortKey: CREATED_AT, reverse: true) { nodes { name createdAt displayFinancialStatus displayFulfillmentStatus totalPriceSet { shopMoney { amount currencyCode } } customer { displayName email } shippingAddress { name address1 address2 city province zip country } } } }"
        }
        "products" => {
            "{ products(first: 100) { nodes { title vendor productType status totalInventory priceRangeV2 { minVariantPrice { amount currencyCode } } } } }"
        }
        "customers" => {
            "{ customers(first: 100) { nodes { displayName email phone numberOfOrders amountSpent { amount currencyCode } defaultAddress { address1 city province zip country } } } }"
        }
        other => return Err(format!("Shopify data must be orders, products or customers, not {other}")),
    })
}

/// A Shopify GraphQL answer's nodes as a table.
pub fn parse_shopify(v: &Value) -> Result<Table, String> {
    if let Some(errors) = v.get("errors") {
        return Err(format!("Shopify refused the request: {}", errors.to_string().chars().take(300).collect::<String>()));
    }
    let data = v.get("data").and_then(Value::as_object).ok_or("Shopify sent no data")?;
    let nodes = data.values().next().and_then(|c| c.get("nodes")).and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(flatten(&nodes))
}

/// QuickBooks' query answer (`QueryResponse.<Entity>`) as a table.
pub fn parse_qbo(v: &Value, what: &str) -> Result<Table, String> {
    if let Some(f) = v.get("Fault") {
        return Err(format!("QuickBooks refused the request: {}", f.to_string().chars().take(300).collect::<String>()));
    }
    let list = v.get("QueryResponse").and_then(|q| q.get(what)).and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(flatten(&list))
}

/// QuickBooks entities the query may name.
pub const QBO_ENTITIES: [&str; 7] = ["Customer", "Invoice", "Item", "Vendor", "Estimate", "Bill", "Employee"];

/// Standard base64 (for the HTTP Basic header QuickBooks' token endpoint takes).
pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Percent-encoding for a URL query value.
pub fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
mod net {
    use std::time::Duration;

    use serde_json::{Value, json};
    use wordcraft_secrets::{Secret, SecretStore};

    use super::{
        QBO_CLIENT_ID, QBO_CLIENT_SECRET, QBO_ENTITIES, SHEETS_KEY, Source, Table, base64, key, parse_qbo, parse_sheets, parse_shopify, qbo_refresh,
        shopify_key, shopify_query, url_encode,
    };

    fn agent() -> ureq::Agent {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .build()
            .into()
    }

    fn read(resp: ureq::http::Response<ureq::Body>, what: &str) -> Result<Value, String> {
        let status = resp.status().as_u16();
        let text = resp.into_body().into_with_config().limit(32 << 20).read_to_string().map_err(|e| format!("{what}: {e}"))?;
        let v: Value = serde_json::from_str(&text).map_err(|_| format!("{what} answered {status} with something that isn't JSON"))?;
        if status >= 400 {
            let detail = v.get("error").or_else(|| v.get("errors")).or_else(|| v.get("Fault")).map(|e| e.to_string()).unwrap_or_default();
            return Err(format!("{what} answered {status}: {}", detail.chars().take(300).collect::<String>()));
        }
        Ok(v)
    }

    pub(super) fn fetch(source: &Source, secrets: &dyn SecretStore) -> Result<Table, String> {
        match source {
            Source::Csv { .. } => Err("a CSV file is read locally".into()),
            Source::Sheets { spreadsheet, range } => {
                let k = key(secrets, SHEETS_KEY, "The Google Sheets API key")?;
                let url = format!(
                    "https://sheets.googleapis.com/v4/spreadsheets/{}/values/{}?key={}",
                    url_encode(spreadsheet.trim()),
                    url_encode(range.trim()),
                    url_encode(k.expose())
                );
                let resp = agent().get(&url).call().map_err(|e| format!("Google Sheets: {}", redact(&e.to_string(), &k)))?;
                Ok(parse_sheets(&read(resp, "Google Sheets")?))
            }
            Source::Shopify { shop, what } => {
                let shop = shop.trim().trim_start_matches("https://").trim_end_matches('/').to_ascii_lowercase();
                if !shop.ends_with(".myshopify.com") || shop.contains('/') {
                    return Err("the shop must be its myshopify.com address, e.g. my-store.myshopify.com".into());
                }
                let token = key(secrets, &shopify_key(&shop), "The Shopify access token")?;
                let url = format!("https://{shop}/admin/api/2025-10/graphql.json");
                let resp = agent()
                    .post(&url)
                    .header("X-Shopify-Access-Token", token.expose())
                    .header("Content-Type", "application/json")
                    .send(json!({"query": shopify_query(what)?}).to_string())
                    .map_err(|e| format!("Shopify: {}", redact(&e.to_string(), &token)))?;
                parse_shopify(&read(resp, "Shopify")?)
            }
            Source::QuickBooks { realm, what, sandbox } => {
                if !QBO_ENTITIES.contains(&what.as_str()) {
                    return Err(format!("QuickBooks data must be one of {}", QBO_ENTITIES.join(", ")));
                }
                if realm.is_empty() || !realm.chars().all(|c| c.is_ascii_digit()) {
                    return Err("the QuickBooks company id is the number in its address".into());
                }
                let access = qbo_access(secrets, realm)?;
                let host = if *sandbox { "sandbox-quickbooks.api.intuit.com" } else { "quickbooks.api.intuit.com" };
                let query = format!("select * from {what} maxresults 1000");
                let url = format!("https://{host}/v3/company/{realm}/query?query={}&minorversion=75", url_encode(&query));
                let resp = agent()
                    .get(&url)
                    .header("Authorization", &format!("Bearer {}", access.expose()))
                    .header("Accept", "application/json")
                    .call()
                    .map_err(|e| format!("QuickBooks: {}", redact(&e.to_string(), &access)))?;
                parse_qbo(&read(resp, "QuickBooks")?, what)
            }
        }
    }

    /// A fresh access token from the stored refresh token; QuickBooks hands out a new refresh
    /// token each time, which replaces the stored one.
    fn qbo_access(secrets: &dyn SecretStore, realm: &str) -> Result<Secret, String> {
        let id = key(secrets, QBO_CLIENT_ID, "The QuickBooks app's client id")?;
        let secret = key(secrets, QBO_CLIENT_SECRET, "The QuickBooks app's client secret")?;
        let refresh = key(secrets, &qbo_refresh(realm), "The QuickBooks refresh token")?;
        let basic = base64(format!("{}:{}", id.expose(), secret.expose()).as_bytes());
        let resp = agent()
            .post("https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer")
            .header("Authorization", &format!("Basic {basic}"))
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send(format!("grant_type=refresh_token&refresh_token={}", url_encode(refresh.expose())))
            .map_err(|e| format!("QuickBooks sign-in: {}", redact(&e.to_string(), &refresh)))?;
        let v = read(resp, "QuickBooks sign-in")?;
        if let Some(new) = v.get("refresh_token").and_then(Value::as_str).filter(|r| !r.is_empty() && *r != refresh.expose()) {
            secrets.set(&qbo_refresh(realm), &Secret::new(new)).map_err(|e| e.to_string())?;
        }
        v.get("access_token").and_then(Value::as_str).map(Secret::new).ok_or_else(|| "QuickBooks sent no access token".into())
    }

    fn redact(text: &str, secret: &Secret) -> String {
        wordcraft_secrets::redact(text, &[secret])
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn csv_with_quotes_commas_line_breaks_and_semicolons() {
        let t = parse_csv("Name,Note\r\n\"Smith, Ann\",\"Said \"\"hi\"\"\nthen left\"\nBob,\n\n");
        assert_eq!(t.columns, ["Name", "Note"]);
        assert_eq!(t.rows, [vec!["Smith, Ann".to_string(), "Said \"hi\"\nthen left".into()], vec!["Bob".into(), String::new()]]);
        let t = parse_csv("a;b\n1,5;2\n");
        assert_eq!((t.columns.clone(), t.rows.clone()), (vec!["a".to_string(), "b".into()], vec![vec!["1,5".to_string(), "2".into()]]));
        assert_eq!(t.record(0).unwrap(), [("a".to_string(), "1,5".to_string()), ("b".into(), "2".into())]);
    }

    #[test]
    fn online_answers_become_tables() {
        let sheets = json!({"values": [["Name", "Total"], ["Ann", "12"], ["Bob"]]});
        let t = parse_sheets(&sheets);
        assert_eq!(t.columns, ["Name", "Total"]);
        assert_eq!(t.record(1).unwrap()[1], ("Total".to_string(), String::new()));
        let shop = json!({"data": {"orders": {"nodes": [{"name": "#1001", "customer": {"displayName": "Ann"}, "totalPriceSet": {"shopMoney": {"amount": "12.50", "currencyCode": "USD"}}}]}}});
        let t = parse_shopify(&shop).unwrap();
        // Object keys come in name order.
        assert_eq!(t.columns, ["customer.displayName", "name", "totalPriceSet.shopMoney.amount", "totalPriceSet.shopMoney.currencyCode"]);
        assert_eq!(t.rows[0][2], "12.50");
        assert!(parse_shopify(&json!({"errors": [{"message": "bad"}]})).is_err());
        let qbo = json!({"QueryResponse": {"Customer": [{"DisplayName": "Ann Ltd", "Balance": 30.5, "BillAddr": {"City": "Leeds"}, "Lines": [1]}]}});
        let t = parse_qbo(&qbo, "Customer").unwrap();
        assert_eq!(t.columns, ["Balance", "BillAddr.City", "DisplayName"]);
        assert_eq!(t.rows[0], ["30.5", "Leeds", "Ann Ltd"]);
        assert!(shopify_query("refunds").is_err());
    }

    #[test]
    fn encodings() {
        assert_eq!(base64(b"id:secret"), "aWQ6c2VjcmV0");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(url_encode("Sheet 1!A1:B2"), "Sheet%201%21A1%3AB2");
    }

    #[test]
    fn sources_round_trip_and_name_their_keys() {
        let s = Source::Shopify { shop: "My-Store.myshopify.com".into(), what: "orders".into() };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["kind"], "shopify");
        assert_eq!(serde_json::from_value::<Source>(v).unwrap(), s);
        assert_eq!(s.key_ids(), ["templates.shopify.my-store.myshopify.com"]);
        let missing = fetch(&Source::Sheets { spreadsheet: "x".into(), range: "A1".into() }, &wordcraft_secrets::MemoryStore::new());
        assert!(missing.unwrap_err().contains("isn't stored yet"));
    }
}
