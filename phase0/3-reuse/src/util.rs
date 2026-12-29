//! The three functions of FreehandR's `util.rs` that the files under test call, unchanged.

use serde_json::Value;
use sha2::{Digest, Sha256};

const HEX: &[u8; 16] = b"0123456789abcdef";

pub(crate) fn digest_hex(digest: &[u8]) -> String {
    let mut buf = Vec::with_capacity(digest.len() * 2);
    for &b in digest {
        buf.push(HEX[(b >> 4) as usize]);
        buf.push(HEX[(b & 0x0f) as usize]);
    }
    String::from_utf8(buf).unwrap()
}

pub fn sha_hex(data: &[u8]) -> String {
    digest_hex(&Sha256::digest(data))
}

pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}
