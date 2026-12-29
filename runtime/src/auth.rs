//! API keys. A sign-in with an account isn't part of Rattlehand yet.

use crate::util::{self, truthy};
use rattlehand_json::Value;
use std::path::PathBuf;

/// Rattlehand's own folder, apart from Freehand's.
pub fn home() -> PathBuf {
    match std::env::var("RATTLEHAND_HOME") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => util::home_dir().join(".rattlehand"),
    }
}

/// The key that auth.json has under this variable's name.
pub fn saved_key(env_name: &str) -> Option<String> {
    let saved = util::read_json(&home().join("auth.json")).ok()?;
    saved["api_keys"][env_name].as_str().filter(|key| !key.is_empty()).map(str::to_string)
}

/// The code in an error's body.
pub fn error_code(body: &str) -> Option<String> {
    let data = rattlehand_json::from_str(body).ok()?;
    let code = match &data["error"] {
        Value::Object(error) => error.get("code").filter(|code| truthy(Some(code))).or(error.get("type")),
        Value::String(code) => return Some(code.clone()),
        _ => data.get("code"),
    };
    code.and_then(Value::as_str).map(str::to_string)
}
