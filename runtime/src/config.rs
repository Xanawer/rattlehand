//! The settings of a session, and the one tool.

use crate::{compaction, providers, pyjson, util};
use rattlehand_json::{json, Map, Value};
use std::sync::OnceLock;

/// What config.json is when there is none, and what a key that it leaves out means.
pub fn defaults() -> &'static Map {
    static DEFAULTS: OnceLock<Map> = OnceLock::new();
    DEFAULTS.get_or_init(|| match build() {
        Value::Object(map) => map,
        _ => unreachable!(),
    })
}

fn build() -> Value {
    json!({
        "model": "gpt-6-astra",
        "api_base": "https://api.openai.com/v1",
        "provider": "openai-responses",
        "api_key_env": "OPENAI_API_KEY",
        "auth": "auto",
        "stream": true,
        "prompt_cache_key": true,
        "reasoning_effort": "high",
        "reasoning_summary": null,
        "service_tier": null,
        "progress_updates": false,
        "max_output_tokens": null,
        "parallel_tool_calls": true,
        "keep_reasoning_items": true,
        "compaction": compaction::defaults(),
        "workdir": "/app",
        "bash_timeout_s": 120,
        "cache_keepalive_s": 240,
        "cache_keepalive_max": null,
        "tool_output_max_chars": 40000,
        "image_max_bytes": 4000000,
        "status_line": true,
        "max_turns": 1000,
        "max_cost_usd": null,
        "pricing_per_token": null,
        "context_window": null,
        "shell_environment_policy": null,
        "send_reasoning": "auto",
        "request_extra": null,
        "accounts": null,
        "retry_budget_s": null,
        "request_max_retries": 4,
        "stream_max_retries": 5,
        "unbounded_connection_retries": true,
        "stream_idle_timeout_ms": 300000,
        "_doc": doc(),
    })
}

/// What each key means, for whoever edits the file. Apart from the rest, since one `json!` of both nests too deep.
fn doc() -> Value {
    json!({
        "model": "logical model name sent to the API (the proxy at api_base maps it to deployments)",
        "api_base": "OpenAI-compatible Responses API base URL including the version; POST {api_base}/responses",
        "provider": "openai-responses | anthropic | openai-chat: the API, and the native format of \
            transcript.json",
        "api_key_env": "environment variable holding the API key; unset = no key (e.g. behind a proxy)",
        "auth": "auto | api_key | none: auto and api_key send the API key from api_key_env, or no Authorization \
            header when there is none",
        "stream": "stream responses as server-sent events; always on with a ChatGPT sign-in, which requires it",
        "prompt_cache_key": "send the session ID as prompt_cache_key and as the session_id header, so the \
            provider routes every turn of the session to the same prompt cache",
        "reasoning_effort": "reasoning effort or persistent on supported Responses models",
        "reasoning_summary": "auto | concise | detailed: ask for reasoning summaries to show the person; null = \
            none",
        "service_tier": "openai-responses: processing tier sent unchanged, e.g. priority; null = omit the field",
        "progress_updates": "progress instructions and bounded silence reminders; interactive sessions default \
            to true",
        "max_output_tokens": "cap on output tokens per model call; null = no cap",
        "parallel_tool_calls": "whether the model may emit several tool calls in one turn (they run in order)",
        "keep_reasoning_items": "keep encrypted reasoning items in the transcript (continuity of reasoning \
            across turns)",
        "workdir": "cwd of bash and the base for relative paths",
        "bash_timeout_s": "default seconds before a bash command is killed (bash may pass timeout_s per call)",
        "cache_keepalive_s": "anthropic: while a command runs, refresh the prompt cache this many seconds after \
            the last request began, so that a wait longer than the cache's five-minute lifetime does not make \
            the next call write the whole context again; null or 0 = never",
        "cache_keepalive_max": "most refreshes during one command; null = as many as cost less than writing the \
            context again at the model's prices",
        "tool_output_max_chars": "a tool result longer than this is truncated in the middle in the transcript; \
            the full text is saved under log/outputs/",
        "image_max_bytes": "largest image file attached from the person's message (pasted, dropped or named)",
        "status_line": "append a one-line status (turn, context size, tokens, cost, elapsed) after every turn",
        "max_turns": "maximum loop iterations per run or user message; null = unlimited",
        "max_cost_usd": "the loop stops when the accumulated cost exceeds this; null = unlimited",
        "pricing_per_token": "USD per token used for the cost shown to you: input, cached_input, output and \
            optionally cache_write (default: the input rate); null = the built-in price of the model (a gateway \
            prefix such as gw- is ignored), or no cost shown when the model is unknown",
        "context_window": "the model's context window in tokens, shown to you in the status line; null = not \
            shown",
        "shell_environment_policy": "Subprocess env filter: inherit (all|core|none), ignore_default_excludes, \
            exclude, include_only, set",
        "send_reasoning": "openai-chat: auto | true | false: send earlier reasoning back where the model expects \
            it",
        "request_extra": "openai-chat: extra request fields for the service, e.g. {\"reasoning\": {\"effort\": \
            \"high\"}}",
        "retry_budget_s": "optional cap on accumulated retry waits per model call, excluding request time; null \
            = use retry counts and keep waiting for a lost network",
        "request_max_retries": "HTTP request retries (0-100, default 4)",
        "stream_max_retries": "stream reconnection retries per transport (0-100, default 5)",
        "unbounded_connection_retries": "keep waiting for failed remote connections until cancelled",
        "stream_idle_timeout_ms": "milliseconds without response data before reconnecting (default 300000)",
        "accounts": "gateway prefix -> one account behind it, e.g. {\"gw-\": \"team-a\"}: gw-gpt-6-astra is \
            requested as gw/gpt-6-astra@team-a (LiteLLM deployment names); null = the gateway picks",
    })
}

/// The one tool, bash. Its description names the account commands run as (root in most task containers).
pub fn tool_specs(user: &str) -> Vec<Value> {
    vec![json!({
        "type": "function",
        "name": "bash",
        "description": format!(
            "Run a bash command (bash -lc) as {user} in the workdir from config.json. Returns combined stdout+stderr \
            and the exit code; the process group is killed after timeout_s seconds (default from config.json). For a \
            job that should keep running, start it detached and log to a file: nohup CMD > LOG 2>&1 &  then read LOG \
            later."),
        "parameters": {
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout_s": {"type": "integer", "description": "seconds before the command is killed"},
            },
            "required": ["command"],
            "additionalProperties": false,
        },
    })]
}

/// Why a tool call cannot run as given, or None. Streamed tool inputs can arrive truncated or mistyped.
pub fn invalid_arguments(name: &str, args: &Value) -> Option<String> {
    if !args.is_object() {
        return Some(format!("{name}: arguments must be a JSON object; nothing was run"));
    }
    if name != "bash" {
        return None;
    }
    if !args["command"].is_string() {
        let received = util::clip(&pyjson::dumps(args), 500);
        return Some(format!("{name}: missing or invalid argument(s) command; nothing was run. Received: {received}"));
    }
    let digits = |text: &str| {
        let text = util::strip(text);
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    let right = match &args["timeout_s"] {
        Value::Null | Value::Number(_) | Value::Bool(_) => true,
        Value::String(text) => digits(text),
        _ => false,
    };
    (!right).then(|| "bash: timeout_s must be a number of seconds; nothing was run".into())
}

/// The settings that `raw`, the text of config.json, gives.
pub fn parse(raw: &[u8]) -> Result<Map, String> {
    let data = rattlehand_json::from_slice(raw).map_err(|why| why.to_string())?;
    let data = data.as_object().ok_or("config.json must be a JSON object")?;
    compaction::validate(data.get("compaction"))?;
    for key in ["progress_updates", "request_user_input"] {
        if data.get(key).is_some_and(|value| !value.is_boolean()) {
            return Err(format!("{key} must be true or false"));
        }
    }
    let mut cfg = defaults().clone();
    cfg.extend(data.clone());
    if !util::truthy(data.get("api_key_env")) {
        // Not the default OPENAI_API_KEY for a config that names none: key_env() decides, by the address.
        cfg.insert("api_key_env".into(), Value::Null);
    }
    Ok(cfg)
}

/// Python's `int(value)` or `float(value)`, or the error that it raises.
fn number(value: &Value, whole: bool) -> Result<Value, String> {
    let kind = match value {
        Value::Bool(yes) => return Ok(json!(i64::from(*yes))),
        Value::Number(_) if !whole || value.as_i64().is_some() => return Ok(value.clone()),
        Value::Number(_) => {
            return match value.as_f64().unwrap_or(f64::NAN) {
                nan if nan.is_nan() => Err("ValueError: cannot convert float NaN to integer".into()),
                far if far.is_infinite() => Err("OverflowError: cannot convert float infinity to integer".into()),
                near => Ok(json!(near as i64)),
            }
        }
        Value::String(text) => {
            let bare = util::strip(text);
            let read = if whole { bare.parse::<i64>().ok().map(Value::from) } else { bare.parse().ok().map(util::float) };
            return read.ok_or_else(|| {
                let shown = util::python_repr(text);
                if whole {
                    format!("ValueError: invalid literal for int() with base 10: {shown}")
                } else {
                    format!("ValueError: could not convert string to float: {shown}")
                }
            });
        }
        Value::Null => "NoneType",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    };
    Err(if whole {
        format!("TypeError: int() argument must be a string, a bytes-like object or a real number, not '{kind}'")
    } else {
        format!("TypeError: float() argument must be a string or a real number, not '{kind}'")
    })
}

/// Makes numbers of the settings that count or limit something, as Python does where it uses them. A value that is no
/// number ends the run here, before any request, and not at its first use, which can come after calls that cost money.
pub fn settle(cfg: &mut Map) -> Result<(), String> {
    let whole = ["max_turns", "tool_output_max_chars", "context_window", "request_max_retries", "stream_max_retries"];
    let real = ["max_cost_usd", "retry_budget_s", "stream_idle_timeout_ms"];
    for (key, whole) in whole.iter().map(|key| (*key, true)).chain(real.iter().map(|key| (*key, false))) {
        // Null, 0 and "" mean the default, or no limit, except where 0 is a limit.
        let given = cfg.get(key).filter(|given| if whole { util::truthy(Some(given)) } else { !given.is_null() });
        if let Some(given) = given.cloned() {
            cfg.insert(key.into(), number(&given, whole).map_err(|why| format!("{why} ({key} in config.json)"))?);
        }
    }
    Ok(())
}

/// Whether this model, address and key can have the effort "persistent". The model's name alone doesn't say that a
/// gateway has the clock that this needs.
pub fn supports_persistent(cfg: &Map) -> bool {
    let text = |key: &str, default: &'static str| match cfg.get(key) {
        value if !util::truthy(value) => default.to_string(),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    };
    let (own, _) = providers::defaults(providers::RESPONSES);
    text("provider", providers::RESPONSES) == providers::RESPONSES
        && cfg.get("model").and_then(Value::as_str) == Some("gpt-6.3-astra")
        && !util::truthy(cfg.get("gateway"))
        && text("api_base", own).trim_end_matches('/') == own
        && ["auto", "api_key"].contains(&text("auth", "auto").as_str())
}
