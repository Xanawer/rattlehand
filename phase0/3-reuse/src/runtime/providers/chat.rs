//! The two methods of FreehandR's `providers/chat.rs` that `convert.rs` calls, unchanged.

use super::Provider;
use serde_json::{json, Value};

pub struct Chat;

impl Provider for Chat {
    fn user(&self, parts: &[Value]) -> Value {
        if parts.iter().all(|p| p.get("type").and_then(Value::as_str) == Some("input_text")) {
            let text: String = parts.iter().map(|p| p.get("text").and_then(Value::as_str).unwrap_or("")).collect();
            return json!({"role": "user", "content": text});
        }
        let content: Vec<Value> = parts
            .iter()
            .map(|p| {
                if p.get("type").and_then(Value::as_str) == Some("input_image") {
                    json!({"type": "image_url",
                        "image_url": {"url": p.get("image_url").cloned().unwrap_or(Value::Null)}})
                } else {
                    json!({"type": "text", "text": p.get("text").and_then(Value::as_str).unwrap_or("")})
                }
            })
            .collect();
        json!({"role": "user", "content": content})
    }

    fn note(&self, text: &str) -> Value {
        json!({"role": "user", "content": text})
    }
}
