//! The parts of FreehandR's `providers/mod.rs` that `convert.rs` calls. The trait has only its two methods.

pub mod chat;
pub mod convert;

use serde_json::Value;

pub const COPILOT: &str = "copilot";
pub const RESPONSES: &str = "openai-responses";
pub const ANTHROPIC: &str = "anthropic";
pub const CHAT: &str = "openai-chat";

pub trait Provider {
    /// A user message from Responses-style parts (input_text / input_image).
    fn user(&self, parts: &[Value]) -> Value;
    fn note(&self, text: &str) -> Value;
}

pub fn data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (head, data) = rest.split_once(";base64,")?;
    Some((head.to_string(), data.to_string()))
}

/// Text of every text-like part, input_text included.
pub fn plain(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter(|p| matches!(p.get("type").and_then(Value::as_str), Some("text" | "input_text" | "output_text")))
            .map(|p| match p.get("text") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(o) => o.to_string(),
            })
            .collect(),
        _ => String::new(),
    }
}
