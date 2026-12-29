//! FreehandR's names for `json.dumps` and the hashes of its text, over the proved writer.
//!
//! Python compares hashes of files (transcript.json against meta.json) and of requests (the call trace), so every
//! byte matters.

use crate::sha2::{Digest, Sha256};
use crate::util::digest_hex;
use rattlehand_json::{quoted, Layout, Map, Value};

pub use rattlehand_json::{dumps as to_string, float_repr, Style};

/// `json.dumps(v)`.
pub const DEFAULT: Style = Style { layout: Layout::Spaced, ensure_ascii: true };
/// `json.dumps(v, ensure_ascii=False)`.
pub const UNICODE: Style = Style { layout: Layout::Spaced, ensure_ascii: false };
/// `json.dumps(v, ensure_ascii=False, separators=(",", ":"))`: the call trace.
pub const COMPACT: Style = Style { layout: Layout::Compact, ensure_ascii: false };
/// `json.dumps(v, indent=1, ensure_ascii=False)`: transcript.json, meta.json, config.json.
pub const FILE: Style = Style { layout: Layout::Lines, ensure_ascii: false };
/// `json.dumps(v, indent=1)`.
pub const FILE_ASCII: Style = Style { layout: Layout::Lines, ensure_ascii: true };

pub fn dumps(v: &Value) -> String {
    to_string(v, DEFAULT)
}

pub fn push_to(out: &mut String, v: &Value, style: Style) {
    out.push_str(&to_string(v, style));
}

pub fn to_string_with_newline(v: &Value, style: Style) -> String {
    to_string(v, style) + "\n"
}

pub fn to_string_object(m: &Map, style: Style) -> String {
    to_string(&Value::Object(m.clone()), style)
}

pub fn to_string_object_with_newline(m: &Map, style: Style) -> String {
    to_string_object(m, style) + "\n"
}

pub fn dumps_object(m: &Map) -> String {
    to_string_object(m, DEFAULT)
}

/// The text of transcript.json.
pub fn to_string_items_file(items: &[Value]) -> String {
    let mut m = Map::new();
    m.insert("items".to_string(), Value::Array(items.to_vec()));
    to_string_with_newline(&Value::Object(m), FILE)
}

fn separators(style: Style) -> (&'static str, &'static str) {
    match style.layout {
        Layout::Compact => (",", ":"),
        _ => (", ", ": "),
    }
}

/// An object on one line, each field's text made by `field`.
fn object_by(m: &Map, style: Style, mut field: impl FnMut(&str, &Value) -> String) -> String {
    let (comma, colon) = separators(style);
    let mut out = "{".to_string();
    for (i, (k, v)) in m.iter().enumerate() {
        if i > 0 {
            out.push_str(comma);
        }
        out.push_str(&quoted(k, style.ensure_ascii));
        out.push_str(colon);
        out.push_str(&field(k, v));
    }
    out.push('}');
    out
}

fn array_by(items: &[Value], style: Style, mut item: impl FnMut(usize, &Value) -> String) -> String {
    let texts: Vec<String> = items.iter().enumerate().map(|(i, x)| item(i, x)).collect();
    format!("[{}]", texts.join(separators(style).0))
}

/// `json.dumps(v, sort_keys=True)` on one line. Python sorts by code points, which is the order of UTF-8.
pub fn to_string_sorted(v: &Value, style: Style) -> String {
    match v {
        Value::Array(items) => sorted_slice(items, style),
        Value::Object(m) => {
            let mut m = m.clone();
            m.fields.sort_by(|a, b| a.0.cmp(&b.0));
            object_by(&m, style, |_, x| to_string_sorted(x, style))
        }
        _ => to_string(v, style),
    }
}

fn sorted_slice(items: &[Value], style: Style) -> String {
    array_by(items, style, |_, x| to_string_sorted(x, style))
}

/// The hash of `text` and its length in bytes.
fn hashed(text: &str) -> (String, usize) {
    (digest_hex(&Sha256::digest(text)), text.len())
}

pub fn hash_value(v: &Value, style: Style) -> (String, usize) {
    hashed(&to_string(v, style))
}

pub fn hash_object(m: &Map, style: Style) -> (String, usize) {
    hashed(&to_string_object(m, style))
}

/// The object with the text `hole` instead of the value of `key`.
pub fn push_object_with_hole(out: &mut String, m: &Map, key: &str, hole: &str, style: Style) {
    out.push_str(&object_by(m, style, |k, v| if k == key { quoted(hole, style.ensure_ascii) } else { to_string(v, style) }));
}

pub fn hash_object_with_hole(m: &Map, key: &str, hole: &str, style: Style) -> (String, usize) {
    let mut text = String::new();
    push_object_with_hole(&mut text, m, key, hole, style);
    hashed(&text)
}

/// The object with `items` as the value of `key`, those at `points` changed by `mark`.
pub fn hash_object_with_marked(
    m: &Map,
    key: &str,
    items: &[Value],
    points: &[usize],
    mark: impl Fn(&Value) -> Value,
    style: Style,
) -> (String, usize) {
    let marked = |i: usize, x: &Value| if points.contains(&i) { to_string(&mark(x), style) } else { to_string(x, style) };
    let mut whole = m.clone();
    whole.entry(key).or_insert(Value::Null);
    hashed(&object_by(&whole, style, |k, v| if k == key { array_by(items, style, marked) } else { to_string(v, style) }))
}

pub fn hash_sorted(v: &Value, style: Style) -> String {
    hashed(&to_string_sorted(v, style)).0
}

pub fn hash_sorted_slice(items: &[Value], style: Style) -> String {
    hashed(&sorted_slice(items, style)).0
}

/// `hash_sorted_slice` of the first `prefix` items and of all.
pub fn hash_sorted_slice_prefix_and_full(items: &[Value], prefix: usize, style: Style) -> (String, String) {
    (hash_sorted_slice(&items[..prefix.min(items.len())], style), hash_sorted_slice(items, style))
}

/// The number of characters in `to_string(v, style)`.
pub fn char_len(v: &Value, style: Style) -> usize {
    to_string(v, style).chars().count()
}

/// The text of `frame` before and after the items of the array `key`.
pub fn array_frame(frame: &Map, key: &str) -> Option<(String, String)> {
    let mut prefix = String::new();
    let mut found = false;
    let (comma, colon) = separators(DEFAULT);
    let mut text = "{".to_string();
    for (i, (name, v)) in frame.iter().enumerate() {
        if i > 0 {
            text.push_str(comma);
        }
        text.push_str(&quoted(name, true));
        text.push_str(colon);
        if name == key {
            text.push('[');
            prefix = std::mem::replace(&mut text, "]".to_string());
            found = true;
        } else {
            text.push_str(&dumps(v));
        }
    }
    text.push('}');
    found.then_some((prefix, text))
}
