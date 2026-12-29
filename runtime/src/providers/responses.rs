//! OpenAI Responses API. The transcript is the `input` item list.

use super::{
    check_json_reply, deployment, post, text_of, with_header_retry, Answer, Call, CallError, Hooks, Provider, Request,
    Sse, IMAGE_REMOVED,
};
use crate::pyjson;
use crate::imagefiles;
use crate::util::truthy;
use rattlehand_json::{json, Map, Value};

pub struct Responses;

/// Output items go back without their IDs: with store=false nothing refers to them, and an upstream that pools
/// connections rejects an ID minted on another connection.
const UNSENT_ID: &[&str] = &["message", "reasoning", "function_call"];

const PERSISTENT_DEADLINE: &str = "24h";
/// Only a request with persistent reasoning may have these.
const TIMING_ITEMS: &[&str] = &["reasoning_deadline", "current_time_reminder", "clock_call", "clock_call_output"];

fn ty(v: &Value) -> &str {
    v.get("type").and_then(Value::as_str).unwrap_or("")
}

fn pick(it: &Value, keys: &[&str]) -> Value {
    let mut m = Map::new();
    for k in keys {
        if let Some(v) = it.get(*k) {
            m.insert(k.to_string(), v.clone());
        }
    }
    Value::Object(m)
}

/// What of the transcript can go out. With store=false a reasoning item verifies only by its encrypted content, so
/// one without it would fail every later request; it stays in the transcript.
pub fn sendable(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .filter(|it| !(ty(it) == "reasoning" && !truthy(it.get("encrypted_content"))))
        .map(|it| {
            if UNSENT_ID.contains(&ty(it)) && it.get("id").is_some() {
                let mut m = it.as_object().cloned().unwrap_or_default();
                m.remove("id");
                Value::Object(m)
            } else {
                it.clone()
            }
        })
        .collect()
}

/// The 32 hex digits of a session ID in UUID form, as Python's str(uuid.UUID(hex)).
pub fn uuid_form(hex: &str) -> String {
    if hex.len() != 32 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return hex.to_string();
    }
    let hex = hex.to_lowercase();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

impl Responses {
    pub fn body(&self, req: &Request, plan: bool) -> Map {
        let cfg = req.cfg;
        let effort = cfg.get("reasoning_effort").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!("medium"));
        let persistent = effort == "persistent";
        let mut tools = req.tools.to_vec();
        if persistent && !req.compacting {
            tools.push(json!({"type": "clock"}));
        }
        let mut items = sendable(&imagefiles::outgoing(req.items, super::RESPONSES, req.home));
        if !persistent {
            items.retain(|it| !TIMING_ITEMS.contains(&ty(it)));
        }
        let mut body = Map::new();
        let model = cfg.get("model").and_then(Value::as_str).unwrap_or("");
        body.insert("model".into(), json!(deployment(model, cfg.get("accounts"))));
        body.insert("instructions".into(), json!(req.prompt));
        body.insert("input".into(), Value::Array(items));
        body.insert("tools".into(), Value::Array(tools));
        body.insert(
            "parallel_tool_calls".into(),
            json!(cfg.get("parallel_tool_calls").map(|v| truthy(Some(v))).unwrap_or(true)),
        );
        if !persistent {
            body.insert("reasoning".into(), json!({"effort": effort}));
        } else if !req.compacting {
            body.insert(
                "reasoning".into(),
                json!({"experimental": {"persistent": {"deadline": PERSISTENT_DEADLINE}}}),
            );
        }
        body.insert("store".into(), json!(false));
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
        // a ChatGPT sign-in requires streaming
        let stream = cfg.get("stream").map(|v| truthy(Some(v))).unwrap_or(true) || plan;
        body.insert("stream".into(), json!(stream));
        if let Some(tier) = cfg.get("service_tier").filter(|v| !v.is_null()) {
            body.insert("service_tier".into(), tier.clone());
        }
        if truthy(cfg.get("reasoning_summary")) && body.contains_key("reasoning") {
            body["reasoning"]["summary"] = cfg["reasoning_summary"].clone();
        }
        if cfg.get("prompt_cache_key").map(|v| truthy(Some(v))).unwrap_or(true) {
            body.insert("prompt_cache_key".into(), json!(req.session_id));
        }
        if truthy(cfg.get("max_output_tokens")) && !plan {
            // rejected with a ChatGPT sign-in
            if let Some(n) = cfg["max_output_tokens"].as_i64() {
                body.insert("max_output_tokens".into(), json!(n));
            }
        }
        body
    }
}

/// Assemble a streamed Responses API call into the response object a non-streamed call returns. Output items come
/// from `response.output_item.done`; the final `response.completed` (or `response.incomplete`) supplies status and
/// usage. Anything else is a failure.
pub fn read_stream(sse: &mut Sse, hooks: &mut dyn Hooks) -> Result<Value, CallError> {
    // Each item's place, and whether the event named it.
    let mut items: Vec<(i64, bool, Value)> = vec![];
    while let Some((event, data)) = sse.next_event()? {
        if data.trim() == "[DONE]" {
            break;
        }
        let mut d: Value = match rattlehand_json::from_str(&data) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let kind = d.get("type").and_then(Value::as_str).map(str::to_string).or(event).unwrap_or_default();
        hooks.on_stream(&kind, &d)?;
        match kind.as_str() {
            "response.output_item.done" if d.get("item").map(Value::is_object).unwrap_or(false) => {
                // An event that comes again replaces the item at its place. One without a place takes the next.
                let named = d.get("output_index").and_then(Value::as_i64);
                let place = named.unwrap_or(items.len() as i64);
                let item = d["item"].take();
                match items.iter_mut().find(|old| (old.0, old.1) == (place, named.is_some())) {
                    Some(old) => old.2 = item,
                    None => items.push((place, named.is_some(), item)),
                }
            }
            "response.completed" | "response.incomplete" => {
                let mut fin = match d.get_mut("response").map(Value::take) {
                    Some(Value::Object(m)) => m,
                    _ => Map::new(),
                };
                if !items.is_empty() {
                    items.sort_by_key(|p| p.0); // stable, as Python's sorted
                    fin.insert("output".into(), Value::Array(items.into_iter().map(|p| p.2).collect()));
                }
                return Ok(Value::Object(fin));
            }
            "response.failed" => {
                let err = d
                    .get("response")
                    .and_then(|r| r.get("error"))
                    .filter(|e| truthy(Some(e)))
                    .cloned()
                    .unwrap_or(json!({}));
                let code = err.get("code").and_then(Value::as_str).map(str::to_string);
                return Err(CallError::stream_failure(code, pyjson::dumps(&json!({"error": err}))));
            }
            "error" => {
                let code = d
                    .get("code")
                    .and_then(Value::as_str)
                    .or_else(|| d.get("error").and_then(|e| e.get("code")).and_then(Value::as_str))
                    .map(str::to_string);
                return Err(CallError::stream_failure(code, data));
            }
            _ => {}
        }
    }
    Err(CallError::StreamInterrupted("the stream ended before response.completed".into()))
}

fn prepare(req: &Request, token: Option<&str>, kind: &str) -> (Map, String, Vec<(String, String)>) {
    let body = Responses.body(req, kind == "chatgpt");
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(t) = token {
        headers.push(("Authorization".into(), format!("Bearer {t}")));
    }
    if req.cfg.get("prompt_cache_key").map(|v| truthy(Some(v))).unwrap_or(true) {
        // Session affinity: without it the ChatGPT sign-in route sent each call to a different cache.
        headers.push(("session_id".into(), uuid_form(req.session_id)));
    }
    let base = req.cfg.get("api_base").and_then(Value::as_str).unwrap_or(Responses.api_base());
    let url = format!("{}/responses", base.trim_end_matches('/'));
    (body, url, headers)
}

impl Provider for Responses {
    fn name(&self) -> &'static str {
        super::RESPONSES
    }
    fn api_base(&self) -> &'static str {
        "https://api.openai.com/v1"
    }
    fn api_key_env(&self) -> &'static str {
        "OPENAI_API_KEY"
    }
    fn image_part(&self) -> &'static str {
        "an input_image part"
    }

    fn user(&self, parts: &[Value]) -> Value {
        json!({"type": "message", "role": "user", "content": parts})
    }

    fn note(&self, text: &str) -> Value {
        json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": text}]})
    }

    fn tool_result(&self, call_id: &str, output: &str) -> Value {
        json!({"type": "function_call_output", "call_id": call_id, "output": output})
    }

    /// Each output goes after the run of calls and outputs its call belongs to.
    fn pair_calls(&self, items: &mut Vec<Value>, text: &str) -> usize {
        let have: std::collections::HashSet<String> = items
            .iter()
            .filter(|it| ty(it) == "function_call_output")
            .filter_map(|it| it.get("call_id").and_then(Value::as_str).map(str::to_string))
            .collect();
        let mut out: Vec<Value> = vec![];
        let mut pending: Vec<Value> = vec![];
        let mut added = 0;
        let mut all: Vec<Option<&Value>> = items.iter().map(Some).collect();
        all.push(None);
        for it in all {
            let t = it.map(ty).unwrap_or("");
            if !pending.is_empty() && t != "function_call" && t != "function_call_output" {
                for c in pending.drain(..) {
                    out.push(json!({"type": "function_call_output", "call_id": c, "output": text}));
                    added += 1;
                }
            }
            if let Some(it) = it {
                out.push(it.clone());
                if t == "function_call" {
                    let id = it.get("call_id").and_then(Value::as_str).unwrap_or("");
                    if !have.contains(id) {
                        pending.push(it.get("call_id").cloned().unwrap_or(Value::Null));
                    }
                }
            }
        }
        *items = out;
        added
    }

    fn digest(&self, resp: &Value, keep_reasoning: bool) -> (Vec<Value>, Vec<Call>, String) {
        let mut kept = vec![];
        let mut text = String::new();
        let output = resp.get("output").and_then(Value::as_array).cloned().unwrap_or_default();
        for it in &output {
            match ty(it) {
                "reasoning" => {
                    if keep_reasoning && truthy(it.get("encrypted_content")) {
                        kept.push(pick(it, &["type", "id", "summary", "encrypted_content", "content"]));
                    }
                }
                "message" if it.get("role").and_then(Value::as_str) == Some("user") => kept.push(it.clone()),
                "message" => {
                    let mut message = json!({"type": "message",
                                             "role": it.get("role").cloned().unwrap_or(json!("assistant")),
                                             "id": it.get("id").cloned().unwrap_or(Value::Null),
                                             "content": it.get("content").cloned().unwrap_or(json!([]))});
                    if let Some(phase) = it.get("phase").filter(|v| v.is_string() && truthy(Some(v))) {
                        message["phase"] = phase.clone();
                    }
                    kept.push(message);
                    text += &text_of(it.get("content").unwrap_or(&Value::Null));
                }
                "function_call" => kept.push(pick(it, &["type", "id", "call_id", "name", "arguments"])),
                _ => kept.push(it.clone()),
            }
        }
        let calls = output
            .iter()
            .filter(|it| ty(it) == "function_call")
            .map(|it| Call {
                call_id: it.get("call_id").and_then(Value::as_str).unwrap_or("").to_string(),
                name: it.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                arguments: it
                    .get("arguments")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("{}")
                    .to_string(),
                invalid: None,
            })
            .collect();
        (kept, calls, text)
    }

    fn open_calls(&self, items: &[Value]) -> Vec<String> {
        let answered: std::collections::HashSet<&str> = items
            .iter()
            .filter(|i| ty(i) == "function_call_output")
            .filter_map(|i| i.get("call_id").and_then(Value::as_str))
            .collect();
        items
            .iter()
            .filter(|i| ty(i) == "function_call")
            .filter_map(|i| i.get("call_id").and_then(Value::as_str))
            .filter(|c| !answered.contains(c))
            .map(str::to_string)
            .collect()
    }

    fn strip_images(&self, items: &mut [Value]) -> usize {
        let mut removed = 0;
        for it in items.iter_mut() {
            if let Some(Value::Array(content)) = it.get_mut("content") {
                for part in content.iter_mut() {
                    if ty(part) == "input_image" {
                        removed += 1;
                        *part = json!({"type": "input_text", "text": IMAGE_REMOVED});
                    }
                }
            }
        }
        removed
    }

    fn strip_reasoning(&self, items: &mut Vec<Value>) -> usize {
        let before = items.len();
        items.retain(|it| ty(it) != "reasoning");
        before - items.len()
    }

    fn prune(&self, items: &mut Vec<Value>, entries: &Value, keep: &[String]) {
        let entries = entries.as_array().map_or(&[][..], Vec::as_slice);
        let removed: Vec<&str> = entries
            .iter()
            .filter(|entry| entry["type"] == "reasoning" && entry["action"] == "removed")
            .filter_map(|entry| entry["id"].as_str())
            .filter(|id| !id.is_empty() && !keep.iter().any(|kept| kept == id))
            .collect();
        items.retain(|it| ty(it) != "reasoning" || !it["id"].as_str().is_some_and(|id| removed.contains(&id)));
    }

    fn send(
        &self,
        req: &mut Request,
        token: Option<&str>,
        kind: &str,
        hooks: &mut dyn Hooks,
    ) -> Result<Value, CallError> {
        let (body, url, headers) = prepare(req, token, kind);
        hooks.sending(&body, "input", &[]);
        let out = match post(hooks, &url, &headers, &body)? {
            Answer::Stream(mut s) => {
                let ra = s.retry_after;
                let mut sse = Sse::new(&mut s);
                read_stream(&mut sse, hooks).map_err(|e| with_header_retry(e, ra))?
            }
            Answer::Json(v) => v,
        };
        // read_stream returns only a completed or incomplete response; a JSON answer must be one too.
        check_json_reply(out, |d| {
            matches!(d.get("status").and_then(Value::as_str), Some("completed") | Some("incomplete"))
                && d.get("output").map(Value::is_array).unwrap_or(true)
        })
    }
}
