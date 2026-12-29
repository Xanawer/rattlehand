//! Images in transcripts: sniffing, sizes, and how an edit that only adds images is told apart from other edits.

use crate::pyjson;
use crate::base64;
use rattlehand_json::{json, Map, Value};

pub const IMAGE_TOKENS_EST: i64 = 1500; // a rough per-image figure for the display's estimate (not billed, not sent)
pub const IMAGE_TYPES: &[&str] = &["input_image", "image", "image_url"]; // Responses, Messages, Chat Completions
pub const VIEW_LABEL_CHARS: usize = 400; // text a model may add beside the images it views

fn type_of(v: &Map) -> Option<&str> {
    v.get("type").and_then(Value::as_str)
}

/// (JSON characters without image data, number of images) of transcript items. An image is hundreds of KB of
/// base64 but only a thousand or two tokens, so a context estimate scaled by bytes must leave images out.
pub fn text_size(value: &Value) -> (usize, usize) {
    fn str_chars(s: &str) -> usize {
        let mut n = 2; // quotes
        if s.is_ascii() {
            for &b in s.as_bytes() {
                n += match b {
                    b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
                    0..=0x1f => 6,
                    _ => 1,
                };
            }
        } else {
            for c in s.chars() {
                n += match c {
                    '"' | '\\' | '\n' | '\r' | '\t' | '\u{08}' | '\u{0c}' => 2,
                    c if (c as u32) < 0x20 => 6,
                    _ => 1,
                };
            }
        }
        n
    }
    fn count(v: &Value, images: &mut usize) -> usize {
        match v {
            Value::Null => 4,
            Value::Bool(b) => {
                if *b {
                    4
                } else {
                    5
                }
            }
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    let mut len = usize::from(i < 0);
                    let mut u = i.unsigned_abs();
                    loop {
                        len += 1;
                        u /= 10;
                        if u == 0 {
                            break;
                        }
                    }
                    len
                } else if let Some(mut u) = n.as_u64() {
                    let mut len = 0;
                    loop {
                        len += 1;
                        u /= 10;
                        if u == 0 {
                            break;
                        }
                    }
                    len
                } else {
                    pyjson::float_repr(n.as_f64().unwrap_or(0.0)).len()
                }
            }
            Value::String(s) => str_chars(s),
            Value::Array(a) => {
                if a.is_empty() {
                    return 2;
                }
                let mut total = 2 + (a.len() - 1) * 2; // '[' + ']' + ", " separators
                for x in a {
                    total += count(x, images);
                }
                total
            }
            Value::Object(m) => {
                if let Some(t) = type_of(m) {
                    if IMAGE_TYPES.contains(&t) {
                        *images += 1;
                        // {"type": "<t>"}
                        return 10 + str_chars(t);
                    }
                }
                if m.is_empty() {
                    return 2;
                }
                let mut total = 2 + (m.len() - 1) * 2;
                for (k, x) in m {
                    total += str_chars(k) + 2 + count(x, images); // key + ": " + val
                }
                total
            }
        }
    }
    let mut images = 0;
    (count(value, &mut images), images)
}

/// The context after an edit, from the context before it (`t0` tokens): text scaled by its size, images counted.
/// Returns (estimate, images before, images after).
pub fn estimate_tokens(t0: i64, before: &Value, after: &Value) -> (Option<i64>, usize, usize) {
    let ((b, bi), (a, ai)) = (text_size(before), text_size(after));
    if t0 == 0 || b == 0 {
        return (None, bi, ai);
    }
    let text = (t0 - bi as i64 * IMAGE_TOKENS_EST).max(0) as f64;
    let estimate = text * a as f64 / b as f64 + (ai as i64 * IMAGE_TOKENS_EST) as f64;
    (Some(crate::util::round(estimate, 0) as i64), bi, ai)
}

/// An image part's data (a data: URL, base64, or a URL), whichever of the three formats it is in.
pub fn image_payload(part: &Value) -> String {
    if part.get("type").and_then(Value::as_str) == Some("image") {
        let src = part.get("source").cloned().unwrap_or(Value::Null);
        return src.get("data").or_else(|| src.get("url")).and_then(Value::as_str).unwrap_or("").to_string();
    }
    match part.get("image_url") {
        Some(Value::Object(u)) => u.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

fn be16(b: &[u8]) -> i64 {
    ((b[0] as i64) << 8) | b[1] as i64
}

/// {"kb": size, "w": width, "h": height} of a base64 image (width and height when the header gives them).
pub fn image_size(payload: &str) -> Value {
    fn decode_prefix(b64: &str, max_chars: usize) -> Option<Vec<u8>> {
        let end = if b64.is_ascii() {
            b64.len().min(max_chars)
        } else {
            b64.char_indices().nth(max_chars).map_or(b64.len(), |(i, _)| i)
        };
        let slice = &b64[..end];
        base64::decode(&(slice.to_string() + &"=".repeat(slice.len().wrapping_neg() % 4)))
    }
    let b64 = if payload.starts_with("data:") {
        payload.split_once("base64,").map(|x| x.1).unwrap_or(payload)
    } else {
        payload
    };
    let mut out = Map::new();
    out.insert("kb".into(), json!(b64.len() * 3 / 4 / 1024));
    // PNG (24 B) and GIF (10 B) headers live inside the first 48 base64 chars; only JPEG needs more.
    let Some(first) = decode_prefix(b64, 48) else { return Value::Object(out) };
    if first.starts_with(b"\x89PNG\r\n\x1a\n") && first.len() >= 24 {
        let w = u32::from_be_bytes([first[16], first[17], first[18], first[19]]);
        let h = u32::from_be_bytes([first[20], first[21], first[22], first[23]]);
        out.insert("w".into(), json!(w));
        out.insert("h".into(), json!(h));
    } else if (first.starts_with(b"GIF87a") || first.starts_with(b"GIF89a")) && first.len() >= 10 {
        out.insert("w".into(), json!(u16::from_le_bytes([first[6], first[7]])));
        out.insert("h".into(), json!(u16::from_le_bytes([first[8], first[9]])));
    } else if first.starts_with(b"\xff\xd8\xff") {
        let Some(head) = decode_prefix(b64, 87_384) else { return Value::Object(out) };
        let mut i = 2;
        while i + 9 < head.len() && head[i] == 0xFF {
            let marker = head[i + 1];
            let length = be16(&head[i + 2..i + 4]) as usize;
            if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
                out.insert("h".into(), json!(be16(&head[i + 5..i + 7])));
                out.insert("w".into(), json!(be16(&head[i + 7..i + 9])));
                break;
            }
            i += 2 + length;
        }
    }
    Value::Object(out)
}

/// `json.dumps(v, sort_keys=True, ensure_ascii=False)`.
pub fn sorted_dumps(v: &Value) -> String {
    pyjson::to_string_sorted(v, pyjson::UNICODE)
}

const TEXT_TYPES: &[&str] = &["text", "input_text", "output_text"];

/// A transcript flattened for comparing two versions of it: ('t', text), ('i', image data), ('u', a user message's
/// own fields) and ('o', anything else's own fields). A string content and a list of one text block are the same.
fn edit_tokens(value: &Value, out: &mut Vec<(char, String)>) {
    match value {
        Value::String(s) => out.push(('t', s.clone())),
        Value::Array(a) => a.iter().for_each(|v| edit_tokens(v, out)),
        Value::Object(m) => {
            let t = type_of(m);
            if t.map(|t| IMAGE_TYPES.contains(&t)).unwrap_or(false) {
                out.push(('i', image_payload(value)));
            } else if (t.is_none() || TEXT_TYPES.contains(&t.unwrap_or("")))
                && m.get("text").map(Value::is_string).unwrap_or(false)
                && !m.contains_key("content")
            {
                out.push(('t', m["text"].as_str().unwrap_or("").to_string()));
            } else {
                let own: Map =
                    m.iter().filter(|(k, _)| k.as_str() != "content").map(|(k, v)| (k.clone(), v.clone())).collect();
                let is_user = own.get("role").and_then(Value::as_str) == Some("user")
                    && matches!(own.get("type").and_then(Value::as_str), None | Some("message"));
                out.push((if is_user { 'u' } else { 'o' }, sorted_dumps(&Value::Object(own))));
                if let Some(c) = m.get("content") {
                    edit_tokens(c, out);
                } else {
                    edit_tokens(&Value::Null, out);
                }
            }
        }
        Value::Null => {}
        other => out.push(('o', pyjson::dumps(other))),
    }
}

/// Whether an item is a user message of images and perhaps text.
pub fn image_message(item: &Value) -> bool {
    if item["role"] != "user" || !(item["type"].is_null() || item["type"] == "message") {
        return false;
    }
    let mut parts = vec![];
    edit_tokens(&item["content"], &mut parts);
    parts.iter().any(|part| part.0 == 'i') && parts.iter().all(|part| ['i', 't'].contains(&part.0))
}

/// When an edit only puts images into the transcript, the way the prompt tells the model to view one, the new
/// images' sizes; None when it changed anything else.
pub fn viewed_images(before: &Value, after: &Value) -> Option<Vec<Value>> {
    let (mut a, mut b) = (vec![], vec![]);
    edit_tokens(before, &mut a);
    edit_tokens(after, &mut b);
    let had: std::collections::HashSet<&String> = a.iter().filter(|t| t.0 == 'i').map(|t| &t.1).collect();
    let added: Vec<String> = b.iter().filter(|t| t.0 == 'i' && !had.contains(&t.1)).map(|t| t.1.clone()).collect();
    if added.is_empty() {
        return None;
    }
    let a: Vec<_> = a.into_iter().filter(|t| t.0 != 'i').collect();
    let b: Vec<_> = b.into_iter().filter(|t| t.0 != 'i').collect();
    let (mut i, mut label) = (0, 0);
    for t in &b {
        if i < a.len() && *t == a[i] {
            i += 1;
        } else if t.0 == 't' {
            label += t.1.chars().count();
        } else if t.0 != 'u' {
            return None;
        }
    }
    if i < a.len() || label > VIEW_LABEL_CHARS {
        return None;
    }
    Some(added.iter().map(|d| image_size(d)).collect())
}
