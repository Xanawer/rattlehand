//! What a failed model call means: which failures a retry or an edit can fix, and the service's own message.

use crate::http::NetError;
use crate::regex::Regex;
use crate::{auth, compaction, http, pyjson, util};
use rattlehand_json::Value;
use std::fmt;
use std::io;
use std::sync::OnceLock;

pub const RETRY_DELAY_S: f64 = 0.2;
pub const CONNECTION_RETRY_DELAY_S: f64 = 5.0;
/// Attempts at an address on this machine that refuses, before the turn says so.
pub const LOCAL_REFUSED_TRIES: u32 = 3;
pub const USAGE_LIMIT_CODE: &str = "subscription_sharing_usage_limit_exceeded";
/// Error codes that retrying cannot fix.
const NON_RETRYABLE_CODES: &[&str] = &[
    "subscription_sharing_usage_limit_exceeded",
    "subscription_sharing_user_not_eligible",
    "subscription_sharing_unsupported_capability",
    "subscription_sharing_route_not_supported",
    "subscription_sharing_invalid_user",
    "chatpass_v2_scope_not_authorized",
    "chatpass_v2_invalid_authorization_context",
    "insufficient_quota",
    "quota_exceeded",
    "usage_limit_reached",
    "billing_hard_limit_reached",
    "invalid_api_key",
    "authentication_error",
    "permission_error",
    "invalid_request_error",
    "context_length_exceeded",
    "model_not_found",
    "content_policy_violation",
    "invalid_prompt",
    "reasoning_deadline_exceeded",
];

pub fn non_retryable(code: Option<&str>) -> bool {
    code.is_some_and(|code| NON_RETRYABLE_CODES.contains(&code))
}

/// Whether `text` has a match of the pattern, which `cell` keeps compiled.
pub fn matches(cell: &'static OnceLock<Regex>, pattern: &str, text: &str) -> bool {
    compiled(cell, pattern).is_match(text)
}

fn compiled(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a valid pattern"))
}

/// The APIs' answers to a tool call without a result (Messages, Responses, Chat Completions).
pub fn unpaired(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let pattern = concat!(
        r"(?i)`tool_use` ids were found without `tool_result` blocks|",
        r"No tool output found for function call|must be followed by tool messages responding to each|",
        r"number of function response parts|not the same number of function calls and responses",
    );
    matches(&R, pattern, text)
}

/// Each run of white space as one space, and none at the ends.
fn flat(text: &str) -> String {
    static WHITE: OnceLock<Regex> = OnceLock::new();
    util::strip(&compiled(&WHITE, r"\s+").replace_all(text, " ")).to_string()
}

/// The message inside a service's error body: {"error": {"message"}} (OpenAI, Anthropic, most gateways), a list of
/// those (Google), {"message"} or {"detail"}; an HTML page by its title; anything else as it came, cut short.
pub fn error_detail(body: &str) -> String {
    static TITLE: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let text = util::strip(body);
    let mut data = rattlehand_json::from_str(text).unwrap_or(Value::Null);
    if let Some(first) = data.as_array().and_then(|all| all.first()) {
        data = first.clone();
    }
    if data.is_object() {
        let inner = data.get("error").unwrap_or(&data);
        if let Some(message) = inner.as_str() {
            return innermost(message);
        }
        for key in ["message", "detail", "error_description"] {
            if let Some(message) = inner[key].as_str().filter(|text| !util::strip(text).is_empty()) {
                return innermost(message);
            }
        }
        if let Some(message) = data["detail"].as_str() {
            return innermost(message);
        }
    }
    if let Some(found) = compiled(&TITLE, r"(?is)<title>(.*?)</title>").captures(text) {
        return util::clip(util::strip(&found[1]), 200);
    }
    match flat(&compiled(&TAG, r"<[^>]+>").replace_all(text, " ")) {
        none if none.is_empty() => "no details".into(),
        text => util::clip(&text, 400),
    }
}

/// A gateway (LiteLLM, say) puts the service's whole error body inside its own message. The service's message is the
/// one that says what is wrong.
fn innermost(message: &str) -> String {
    if let Some((inner, _)) = message.find('{').and_then(|start| rattlehand_json::prefix(&message[start..])) {
        let deeper = error_detail(&pyjson::dumps(&inner));
        if deeper != "no details" && !deeper.starts_with('{') {
            return deeper;
        }
    }
    util::clip(&flat(message), 400)
}

/// Some gateways report image validation as an HTTP 200 stream with an unknown error code.
pub fn image_input_error(body: &str) -> bool {
    static WHOLE: OnceLock<Regex> = OnceLock::new();
    static PART: OnceLock<Regex> = OnceLock::new();
    // A generic processing failure can also be transient. Only an explicit rejection of the input is permanent.
    if auth::error_code(body).as_deref() == Some("invalid_request_error")
        && matches(&WHOLE, r"(?i)^could not process (?:the )?image[.!]?$", &error_detail(body))
    {
        return true;
    }
    let pattern = concat!(
        r"(?i)input_image image_url normalization error|\binvalid_image(?:_[a-z]+)?\b|\binvalid image\b|",
        r"\bimage data\b.*\b(?:invalid|valid image|decode)\b",
    );
    matches(&PART, pattern, body)
}

/// A connection refused by an address on this machine (localhost, 127.x, ::1): nothing listens there.
pub fn refused_here(error: &NetError, api_base: &str) -> bool {
    let host = http::origin(api_base).map(|(_, host, _)| host).unwrap_or_default();
    matches!(error, NetError::Refused(_))
        && (["localhost", "::1", "0.0.0.0"].contains(&host.as_str()) || host.starts_with("127."))
}

pub fn retry_delay(attempt: u32) -> f64 {
    RETRY_DELAY_S * 2f64.powi(attempt.min(32) as i32) * (0.9 + 0.2 * util::random_unit())
}

/// An API call that failed for good. `status` 0: no answer at all (the connection, not the service).
#[derive(Debug, Clone)]
pub struct ModelError {
    pub status: u16,
    pub body: String,
    pub code: Option<String>,
    pub retried_s: f64,
}

impl ModelError {
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        let code = auth::error_code(&body);
        ModelError { status, body, code, retried_s: 0.0 }
    }

    pub fn rejects_transcript_edit(&self) -> bool {
        static PLACE: OnceLock<Regex> = OnceLock::new();
        static FAULT: OnceLock<Regex> = OnceLock::new();
        if self.status == 400 {
            return true;
        }
        let message = error_detail(&self.body);
        if self.status == 422 {
            // Only content-schema diagnostics identify the edited history, not tool definitions or model settings.
            // Python's pattern ends in a lookahead. For whether there is a match, a plain group is the same.
            return matches(&PLACE, r"(?i)\b(?:messages|input)(?:\[\d+\]|\.\d+)(?:\.content)?(?:\s|:|$)", &message)
                && matches(&FAULT, r"(?i)\b(?:missing field|invalid type|unknown variant|unknown field)\b", &message);
        }
        // A gateway can accept the HTTP request and reject its tool history inside the stream.
        self.status == 200
            && matches!(self.code.as_deref(), Some("validation_error" | "invalid_request_error"))
            && (message.to_lowercase().contains("no tool call found for function call output") || unpaired(&message))
    }

    pub fn overflow(&self) -> bool {
        compaction::overflow(self.status, self.code.as_deref(), &self.body)
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.status != 0 {
            write!(f, "HTTP {}: ", self.status)?;
        }
        f.write_str(&util::clip(&self.body, 2000))
    }
}

/// An input or output error as Python writes one with its class: `PermissionError: [Errno 13] Permission denied: '/x'`.
/// The model reads this text when a command can't start.
pub fn python_error(error: &io::Error, path: Option<&str>) -> String {
    let Some(number) = error.raw_os_error() else { return format!("ValueError: {error}") };
    let class = match number {
        1 | 13 => "PermissionError",
        2 => "FileNotFoundError",
        3 => "ProcessLookupError",
        4 => "InterruptedError",
        10 => "ChildProcessError",
        11 => "BlockingIOError",
        17 => "FileExistsError",
        20 => "NotADirectoryError",
        21 => "IsADirectoryError",
        32 => "BrokenPipeError",
        104 => "ConnectionResetError",
        110 => "TimeoutError",
        111 => "ConnectionRefusedError",
        _ => "OSError",
    };
    let place = path.map(|path| format!(": {}", util::python_repr(path))).unwrap_or_default();
    format!("{class}: [Errno {number}] {}{place}", util::strerror(error))
}
