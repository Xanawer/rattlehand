//! One loop in which the model decides everything else, including what stays in its context.
//!
//! A run lives in a session's folder. Only edits of the transcript are adopted at run time:
//!
//!   prompt.md         the system prompt; loaded once at the start
//!   config.json       settings; loaded once at the start
//!   task.md           the task (the first user message)
//!   transcript.json   what is sent to the model, rewritten after every turn. An edited file replaces the transcript
//!                     in memory before the next call, and is reverted, with the error shown, if the API rejects it.
//!   log/              journal.jsonl (every call, tool and note), harness.log, outputs/ (whole outputs), result.md
//!   .state/           meta.json (counters, hashes), transcript.last_good.json, last_error.txt
//!
//! The files are those that Freehand writes, so either program can continue a session of the other.

use crate::calltrace::{trace_dir, Trace};
use crate::errors::{self, matches, ModelError};
use crate::http::NetError;
use crate::providers::{self, anthropic::Anthropic, Cached, Call, CallError, Hooks, Provider, Request};
use crate::regex::Regex;
use crate::session::{self, Session, SIGKILL};
use crate::util::{self, float, round, sha_hex, strip, truthy, FileLock};
use crate::{auth, compaction, config, http, imagefiles, images, pricing, progress, pyjson, shellenv};
use rattlehand_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub const NO_RESULT: &str = "[harness] this tool call has no result: the agent process stopped before it returned";
const PERSISTENT_UNAVAILABLE: &str = "Persistent requires a supported model and an OpenAI Responses API key.";
const DEADLINE_EXPIRED: &str = "The Persistent reasoning deadline expired.";
/// How often a wait looks for an interrupt.
const TICK: Duration = Duration::from_millis(50);

/// The person stopped the program (SIGINT).
#[derive(Debug)]
pub struct Interrupted;

/// Why a run ended without a status.
#[derive(Debug)]
pub enum Stop {
    Interrupted,
    /// Another process runs a turn in this session.
    Busy(String),
    /// The program itself failed. The text goes to last_error.txt.
    Broken(String),
}

impl From<Interrupted> for Stop {
    fn from(_: Interrupted) -> Self {
        Stop::Interrupted
    }
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Stop::Broken(errors::python_error(&error, None))
    }
}

/// Why a model call ended without a response.
enum CallFail {
    Model(ModelError),
    /// There is no usable key.
    Key(String),
    Interrupted,
}

impl From<Interrupted> for CallFail {
    fn from(_: Interrupted) -> Self {
        CallFail::Interrupted
    }
}

enum SendFail {
    Call(CallError),
    Final(ModelError),
}

/// Why a command gave no output.
enum ToolFail {
    Interrupted,
    /// The error is the model's to see.
    Failed(String),
}

impl From<Interrupted> for ToolFail {
    fn from(_: Interrupted) -> Self {
        ToolFail::Interrupted
    }
}

/// How a wait for a command went.
enum Waited {
    Ended(i32),
    TimeUp,
}

/// The request for a summary: its own items and settings, with the agent's transport and accounting.
struct SummaryInput {
    cfg: Map,
    items: Vec<Value>,
}

/// The transcript before a compaction that the service hasn't accepted yet.
struct Rollback {
    items: Vec<Value>,
    edited_pending: bool,
}

pub struct Agent {
    h: PathBuf,
    log_dir: PathBuf,
    state_dir: PathBuf,
    out_dir: PathBuf,
    cfg: Map,
    prompt: String,
    items: Vec<Value>,
    transcript_sha: String,
    /// The number of items in the transcript.json that this program last wrote, and its size.
    saved_len: usize,
    saved_bytes: usize,
    /// An edited transcript has not yet been accepted by the API.
    edited_pending: bool,
    /// What the current turn added, which is no part of the provisional edit.
    edit_tail: Vec<Value>,
    /// The estimated context after an edit, until a request reports usage.
    context_est: Option<i64>,
    /// Harness notes queued for the next turn.
    notes: Vec<String>,
    /// The session's transcript and counters have been read: only then is there something of this session to save.
    loaded: Arc<AtomicBool>,
    meta: Map,
    cancel: Arc<AtomicBool>,
    trace: Trace,
    provider: Arc<dyn Provider>,
    tools: Vec<Value>,
    request_ends: Vec<usize>,
    no_stream_options: bool,
    /// The number that the call trace gave to the request being sent.
    req: Option<i64>,
    summary: String,
    pending_summaries: Vec<String>,
    summary_input: Option<SummaryInput>,
    summary_key: String,
    response_started: bool,
    retry_waited: f64,
    /// What the service has in its prompt cache, only while tools run.
    cached: Option<Cached>,
    keepalive_off: bool,
}

fn integer(value: Option<&Value>) -> i64 {
    value.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0)
}

fn number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

fn or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

/// A setting as Python prints it.
fn shown(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(yes)) => if *yes { "True" } else { "False" }.into(),
        Some(other) => pyjson::dumps(other),
    }
}

/// Python's `f"{n:,}"`.
fn thousands(n: i64) -> String {
    format!("{}{}", if n < 0 { "-" } else { "" }, util::commas(n.unsigned_abs()))
}

fn map(value: Value) -> Map {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn characters(text: &str) -> usize {
    text.chars().count()
}

/// A long tool result without its middle. The whole text stays in `full_path`.
pub fn truncate_middle(text: &str, limit: i64, full_path: &str) -> String {
    let count = characters(text);
    if limit <= 0 || count as i64 <= limit {
        return text.to_string();
    }
    let limit = limit as usize;
    let head = limit / 2;
    let tail = limit - head;
    let at = |place: usize| text.char_indices().nth(place).map_or(text.len(), |(at, _)| at);
    let (start, end) = (&text[..at(head)], &text[at(count - tail)..]);
    format!("{start}\n…[{} chars truncated; full output: {full_path}]…\n{end}", count - limit)
}

fn latest_deadline(items: &[Value]) -> Option<Value> {
    items.iter().rev().find(|it| it["type"] == "reasoning_deadline" && truthy(it.get("deadline"))).cloned()
}

fn refuses(content: Option<&Value>) -> bool {
    content.and_then(Value::as_array).is_some_and(|parts| parts.iter().any(|part| part["type"] == "refusal"))
}

/// The items in the text of a transcript.json.
fn transcript_items(raw: &[u8]) -> Result<Vec<Value>, String> {
    let data = rattlehand_json::from_slice(raw).map_err(|why| why.to_string())?;
    let items = match data {
        Value::Object(map) => map.get("items").cloned().ok_or("'items'")?,
        other => other,
    };
    match items {
        Value::Array(items) if items.iter().all(Value::is_object) => Ok(items),
        _ => Err("expected {\"items\": [ {...}, ... ]}".into()),
    }
}

/// Python's `Path.mkdir(parents=True, exist_ok=True)`, with the folder that could not be made.
fn make_folders(path: &Path) -> Result<(), (io::Error, String)> {
    let failed = |why| Err((why, path.to_string_lossy().into_owned()));
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(why) if why.kind() == io::ErrorKind::NotFound => match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                make_folders(parent)?;
                match fs::create_dir(path) {
                    Err(why) if !path.is_dir() => failed(why),
                    _ => Ok(()),
                }
            }
            _ => failed(why),
        },
        Err(_) if path.is_dir() => Ok(()),
        Err(why) => failed(why),
    }
}

/// What a provider reports while a call runs.
struct CallHooks<'a> {
    trace: &'a mut Trace,
    req: &'a mut Option<i64>,
    summary: &'a mut String,
    pending: &'a mut Vec<String>,
    started: &'a mut bool,
    compacting: bool,
    turn: i64,
    cancel: Arc<AtomicBool>,
    idle: Duration,
}

impl Hooks for CallHooks<'_> {
    fn sending(&mut self, body: &Map, key: &str, cache_points: &[usize]) {
        *self.req = Some(self.trace.request(body, key, self.turn, cache_points));
    }

    fn on_stream(&mut self, kind: &str, data: &Value) -> Result<(), CallError> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(CallError::Cancelled);
        }
        if self.compacting {
            return Ok(());
        }
        if kind == "response.reasoning_summary_text.delta" {
            self.summary.push_str(text(data.get("delta")));
        } else if kind == "response.reasoning_summary_part.done" && !self.summary.is_empty() {
            self.trace.note(*self.req, "summary", map(json!({"text": self.summary.as_str()})));
            // A failed attempt's thoughts must not reappear after reloading the conversation.
            self.pending.push(util::clip(self.summary, 20000));
            self.summary.clear();
        }
        Ok(())
    }

    fn started(&mut self) {
        *self.started = true;
    }

    fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    fn idle_timeout(&self) -> Duration {
        self.idle
    }
}

/// For a request that only keeps the prompt cache alive: nobody follows it.
struct Unseen {
    cancel: Arc<AtomicBool>,
    idle: Duration,
}

impl Hooks for Unseen {
    fn sending(&mut self, _body: &Map, _key: &str, _cache_points: &[usize]) {}

    fn on_stream(&mut self, _kind: &str, _data: &Value) -> Result<(), CallError> {
        Ok(())
    }

    fn started(&mut self) {}

    fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    fn idle_timeout(&self) -> Duration {
        self.idle
    }
}

impl Agent {
    pub fn new(root: &Path, cancel: Arc<AtomicBool>, loaded: Arc<AtomicBool>) -> io::Result<Agent> {
        let log_dir = root.join("log");
        let state_dir = root.join(".state");
        let out_dir = log_dir.join("outputs");
        for folder in [&log_dir, &state_dir, &out_dir] {
            fs::create_dir_all(folder)?;
        }
        let meta = map(json!({
            "turn": 0, "t0": float(util::now()), "status": "running", "finish_summary": null, "model_calls": 0,
            "input_tokens": 0, "cached_tokens": 0, "cache_write_tokens": 0, "output_tokens": 0, "reasoning_tokens": 0,
            "cost_usd": 0.0,
            "last_context_tokens": 0, "model_latency_s": 0.0, "throttle_waits": 0, "throttle_wait_s": 0.0,
            "tool_calls": 0, "bash_calls": 0, "patches": 0, "images": 0,
            "restarts": 0, "crashes": 0, "transcript_edits": 0, "config_reloads": 0, "prompt_reloads": 0,
            "src_hash": "", "transcript_sha": "", "version": crate::VERSION, "cost_known": true,
            "session_id": util::uuid(), "auth": null,
        }));
        Ok(Agent {
            h: root.to_path_buf(),
            log_dir,
            state_dir,
            out_dir,
            cfg: config::defaults().clone(),
            prompt: String::new(),
            items: vec![],
            transcript_sha: String::new(),
            saved_len: 0,
            saved_bytes: 0,
            edited_pending: false,
            edit_tail: vec![],
            context_est: None,
            notes: vec![],
            loaded,
            meta,
            cancel,
            trace: Trace::new(&trace_dir(root)),
            provider: providers::get(None).expect("the default provider"),
            tools: config::tool_specs(&util::user()),
            request_ends: vec![],
            no_stream_options: false,
            req: None,
            summary: String::new(),
            pending_summaries: vec![],
            summary_input: None,
            summary_key: String::new(),
            response_started: false,
            retry_waited: 0.0,
            cached: None,
            keepalive_off: false,
        })
    }

    fn model(&self) -> String {
        shown(self.cfg.get("model"))
    }

    fn count(&self, key: &str) -> i64 {
        integer(self.meta.get(key))
    }

    fn add(&mut self, key: &str, more: i64) {
        let sum = self.count(key) + more;
        self.set(key, json!(sum));
    }

    fn set(&mut self, key: &str, value: Value) {
        self.meta.insert(key.into(), value);
    }

    fn cost(&self) -> f64 {
        number(self.meta.get("cost_usd"))
    }

    fn cost_known(&self) -> bool {
        self.meta.get("cost_known").is_none_or(|known| truthy(Some(known)))
    }

    // ---- files ------------------------------------------------------------------------------------------------- //

    fn log(&self, message: &str) {
        let line = format!("{} {message}", util::clock());
        let _ = util::append_line(&self.log_dir.join("harness.log"), &line);
        eprintln!("{line}");
    }

    fn journal(&self, kind: &str, fields: Value) {
        let mut record =
            map(json!({"ts": float(round(util::now(), 3)), "turn": or_null(self.meta.get("turn")), "kind": kind}));
        record.extend(map(fields));
        let line = pyjson::to_string_object(&record, pyjson::UNICODE);
        let _ = util::append_line(&self.log_dir.join("journal.jsonl"), &line);
    }

    fn check_cancel(&self) -> Result<(), Interrupted> {
        if self.cancel.load(Ordering::Relaxed) { Err(Interrupted) } else { Ok(()) }
    }

    fn sleep(&self, seconds: f64) -> Result<(), Interrupted> {
        let end = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
        loop {
            self.check_cancel()?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(TICK));
        }
    }

    fn load_config(&mut self) -> io::Result<()> {
        let path = self.h.join("config.json");
        let raw = match fs::read(&path) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => {
                util::write_json(&path, &Value::Object(config::defaults().clone()))?
            }
            other => other?,
        };
        match config::parse(&raw) {
            Ok(cfg) => self.cfg = cfg,
            Err(why) => self.notes.push(format!(
                "[harness] config.json is not valid JSON ({why}); the previous settings stay in effect."
            )),
        }
        Ok(())
    }

    fn load_prompt(&mut self) -> io::Result<()> {
        let path = self.h.join("prompt.md");
        let raw = match fs::read(&path) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => {
                let default = b"You are a coding agent.\n".to_vec();
                fs::write(&path, &default)?;
                default
            }
            other => other?,
        };
        let raw = String::from_utf8(raw).map_err(|why| io::Error::new(io::ErrorKind::InvalidData, why))?;
        // The prompt names the transcript by its real path, wherever this session lives, and an image in the words of
        // the API whose format transcript.json is in.
        self.prompt = raw
            .replace("{transcript_path}", &self.h.join("transcript.json").to_string_lossy())
            .replace("{image_part}", self.provider.image_part());
        if self.cfg.get("progress_updates") == Some(&Value::Bool(true)) {
            self.prompt.push_str(progress::PROMPT);
        }
        Ok(())
    }

    /// A harness note to the model: a developer message, on Claude a system message where the model takes one (else
    /// user text), on Chat Completions user text.
    fn append_note(&mut self, text: &str) {
        let model = self.model();
        self.provider.add_note(&mut self.items, &model, text);
    }

    fn flush_notes(&mut self) {
        if !self.notes.is_empty() {
            let text = std::mem::take(&mut self.notes).join("\n");
            self.append_note(&text);
        }
    }

    /// Give tool calls left without a result (a crash mid-turn) an error result, so the next request is valid.
    fn repair_tool_pairs(&mut self) -> io::Result<usize> {
        let added = self.provider.pair_calls(&mut self.items, NO_RESULT);
        if added > 0 {
            self.notes.push(format!(
                "[harness] {added} tool call(s) had no result because the agent process stopped before they returned; \
                 each got an error result. Re-run them if still needed."
            ));
            self.journal("tool_result_repair", json!({"added": added}));
            self.save_transcript(true)?;
            self.save_meta()?;
        }
        Ok(added)
    }

    /// A response that a safety classifier stopped ends the turn: none of it is kept in the transcript or run, and
    /// the request is not retried or sent to another model. Returns what the person is told.
    fn handle_refusal(&mut self, resp: &Value) -> Option<String> {
        let mut details = or_null(resp.get("refusal"));
        let output = resp["output"].as_array().map_or(&[][..], Vec::as_slice);
        if details.is_null() && output.iter().any(|item| item["type"] == "message" && refuses(item.get("content"))) {
            details = json!({"type": "refusal"});
        }
        if details.is_null() {
            return None;
        }
        let category = or_null(details.get("category"));
        self.journal("refusal", json!({"details": details, "discarded_blocks": output.len()}));
        let note = json!({"category": category, "discarded_blocks": output.len()});
        self.trace.note(self.req, "refusal", map(note));
        let named = truthy(Some(&category)).then(|| shown(Some(&category)));
        let label = named.as_deref().unwrap_or("unknown");
        self.log(&format!("classifier refusal [{label}] on {}: stopped", self.model()));
        let named = named.map(|name| format!(" ({name})")).unwrap_or_default();
        Some(format!(
            "the model's safety classifier declined this turn{named}; nothing from that response was kept or run"
        ))
    }

    fn capture(&self) -> Vec<Value> {
        imagefiles::capture(&self.items, false, self.provider.name(), &self.cfg, &self.h)
    }

    fn save_transcript(&mut self, good: bool) -> io::Result<()> {
        self.items = self.capture();
        self.set("transcript_edit_pending", json!(self.edited_pending));
        if self.edited_pending && !self.edit_tail.is_empty() {
            self.set("transcript_edit_tail", json!(self.edit_tail));
        } else {
            self.meta.remove("transcript_edit_tail");
        }
        let raw = pyjson::to_string_items_file(&self.items).into_bytes();
        util::write_atomic(&self.h.join("transcript.json"), &raw)?;
        self.saved_bytes = raw.len();
        self.transcript_sha = sha_hex(&raw);
        self.saved_len = self.items.len();
        self.set("transcript_sha", json!(self.transcript_sha));
        // An edited transcript becomes "last good" only once the API has accepted it; a crashed turn never does.
        if good && !self.edited_pending {
            util::write_atomic(&self.state_dir.join("transcript.last_good.json"), &raw)?;
        }
        Ok(())
    }

    /// Adopt an edited transcript.json and keep the current turn's unsaved output. An edit that only appends images
    /// follows that output, so that it keeps the conversation that the reasoning already generated belongs to.
    fn load_transcript_if_edited(&mut self, when: &str) -> io::Result<()> {
        let raw = match fs::read(&self.h.join("transcript.json")) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        let digest = sha_hex(&raw);
        if digest == self.transcript_sha {
            return Ok(());
        }
        let items = match transcript_items(&raw) {
            Ok(items) => items,
            Err(why) => {
                self.notes.push(format!(
                    "[harness] transcript.json was edited but could not be loaded ({why}); the previous transcript is \
                     used."
                ));
                self.transcript_sha = digest;
                return Ok(());
            }
        };
        let before = self.saved_len.min(self.items.len());
        let old = self.items[..before].to_vec();
        let tail = self.items[before..].to_vec();
        let extra = items.get(before..).unwrap_or(&[]).to_vec();
        let append_view = when == "mid-turn"
            && !extra.is_empty()
            && items[..before] == old[..]
            && extra.iter().all(images::image_message);
        self.trace.edit(self.count("turn"), when, &old, &items);
        if !self.edited_pending {
            self.edit_tail = tail.clone();
        }
        let after = items.len();
        let (old, new) = (Value::Array(old), Value::Array(items));
        let viewed = images::viewed_images(&old, &new);
        // tokens: the context before the edit (the last request's real input, or the previous edit's estimate when
        // two edits come before the next request), and an estimate of the edited context until the next request
        let t0 = self.context_est.filter(|t| *t != 0).unwrap_or_else(|| self.count("last_context_tokens"));
        let (t1, i0, i1) = images::estimate_tokens(t0, &old, &new);
        self.context_est = t1;
        self.transcript_sha = digest;
        let mut kept = String::new();
        let (len_before, bytes_before) = (self.saved_len, self.saved_bytes);
        if append_view {
            self.items.extend(extra);
        } else {
            if !tail.is_empty() {
                kept = format!("; the {} items of the current turn were appended after them", tail.len());
            }
            let Value::Array(new) = new else { unreachable!() };
            self.items = new;
            self.items.extend(tail.iter().cloned());
            // What the file now holds, so that a second edit before the next save takes only the items after it.
            (self.saved_len, self.saved_bytes) = (after, raw.len());
        }
        self.edited_pending = true;
        self.add("transcript_edits", 1);
        self.notes
            .push(format!("[harness] loaded your edited transcript.json ({len_before} -> {after} items{kept})."));
        self.journal(
            "transcript_edit",
            json!({"when": when, "items_before": len_before, "items_after": after, "tail": tail.len(),
                "bytes_before": bytes_before, "bytes_after": raw.len(), "tokens_before": (t0 != 0).then_some(t0),
                "tokens_after_est": t1, "images_before": i0, "images_after": i1, "viewed": viewed}),
        );
        Ok(())
    }

    fn save_meta(&mut self) -> io::Result<()> {
        let elapsed = round(util::now() - number(self.meta.get("t0")), 1);
        self.set("elapsed_s", float(elapsed));
        let raw = pyjson::to_string_object_with_newline(&self.meta, pyjson::FILE);
        util::write_atomic(&self.state_dir.join("meta.json"), raw.as_bytes())
    }

    /// The last turn that left a trace. A crash can leave an output on disk before its journal entry or its counter.
    fn recover_turn(&self) -> io::Result<i64> {
        let mut last = 0;
        for entry in fs::read_dir(&self.out_dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            let turn = name.strip_prefix('t').and_then(|rest| rest.strip_suffix(".txt"));
            let Some((turn, call)) = turn.and_then(|rest| rest.split_once("_c")) else { continue };
            let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
            if digits(turn) && digits(call) {
                last = last.max(turn.parse().unwrap_or(0));
            }
        }
        // The last write may have been interrupted, so a line that isn't JSON is skipped.
        for line in fs::read(&self.log_dir.join("journal.jsonl")).unwrap_or_default().split(|byte| *byte == b'\n') {
            if let Ok(record) = rattlehand_json::from_slice(line) {
                last = last.max(record["turn"].as_i64().unwrap_or(0));
            }
        }
        Ok(last)
    }

    /// Resume after a restart. Returns whether there was anything to resume. Counters that cannot be read, or a broken
    /// transcript without a good copy, are an error: starting afresh would write over the session.
    fn load_state(&mut self) -> Result<bool, Stop> {
        let broken = |path: &Path, why: String| Stop::Broken(format!("cannot read {}: {why}", path.display()));
        let path = self.state_dir.join("meta.json");
        let meta = util::read_json_or(&path, Value::Null).map_err(|why| broken(&path, why.to_string()))?;
        let meta = map(meta);
        self.meta.extend(meta.clone());
        if !meta.get("turn").and_then(Value::as_i64).is_some_and(|turn| turn >= 0) {
            let turn = self.recover_turn()?;
            self.set("turn", json!(turn));
        }
        self.edited_pending = truthy(self.meta.get("transcript_edit_pending"));
        self.edit_tail = match meta.get("transcript_edit_tail") {
            Some(Value::Array(tail)) if self.edited_pending => tail.clone(),
            _ => vec![],
        };
        let raw = match fs::read(&self.h.join("transcript.json")) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(!meta.is_empty()),
            other => other?,
        };
        match transcript_items(&raw) {
            Ok(items) => {
                self.items = items;
                self.transcript_sha = sha_hex(&raw);
            }
            Err(_) => {
                self.items = self.last_good()?;
                self.transcript_sha = String::new();
            }
        }
        self.saved_len = self.items.len();
        // A crash can leave the conversation on disk before its counters. Missing spend isn't zero spend.
        if !self.items.is_empty() && !meta.contains_key("cost_usd") {
            self.set("cost_known", json!(false));
        }
        Ok(!meta.is_empty() || !self.items.is_empty())
    }

    fn last_good(&self) -> Result<Vec<Value>, Stop> {
        let path = self.state_dir.join("transcript.last_good.json");
        let broken = |why: String| Stop::Broken(format!("cannot read {}: {why}", path.display()));
        transcript_items(&fs::read(&path).map_err(|why| broken(why.to_string()))?).map_err(broken)
    }

    // ---- model ------------------------------------------------------------------------------------------------- //

    /// The key for the next call and which credential it is: "api_key" or "none".
    fn credentials(&self) -> Result<(Option<String>, &'static str), String> {
        let mode = self.cfg.get("auth").filter(|mode| truthy(Some(mode)));
        match mode.map_or("auto", |mode| mode.as_str().unwrap_or("")) {
            "auto" | "api_key" => {
                let name = providers::key_env(&self.cfg, self.provider.name());
                let key = name.map_or(Ok(None), |name| providers::request_key(&name))?;
                let kind = if key.is_some() { "api_key" } else { "none" };
                Ok((key, kind))
            }
            mode @ ("chatgpt" | "google") => Err(format!(
                "Rattlehand has no {} sign-in yet. Set \"auth\" to \"api_key\" and name the variable that holds the \
                 key in \"api_key_env\" (config.json).",
                if mode == "google" { "Google Cloud" } else { "ChatGPT" }
            )),
            _ => Ok((None, "none")),
        }
    }

    fn retry_limit(&self, key: &str) -> u32 {
        let value = self.cfg.get(key).filter(|value| !value.is_null()).or_else(|| config::defaults().get(key));
        integer(value).clamp(0, 100) as u32
    }

    /// Waits before another attempt. False: the budget for waits is used up.
    fn backoff(
        &mut self,
        wait: f64,
        reason: &str,
        attempt: u32,
        status: Option<u16>,
        layer: &str,
    ) -> Result<bool, Interrupted> {
        // An explicitly configured budget remains an additional cap on waits, not a request deadline.
        if let Some(budget) = self.cfg.get("retry_budget_s").and_then(Value::as_f64) {
            if self.retry_waited + wait > budget {
                return Ok(false);
            }
        }
        let shown = util::fmt_g(wait);
        self.log(&format!("model call failed ({reason}); retrying in {shown}s ({layer} retry {})", attempt + 1));
        self.sleep(wait)?;
        self.retry_waited += wait;
        if status.is_some_and(|status| status == 429 || status >= 500) {
            self.add("throttle_waits", 1);
            let waited = number(self.meta.get("throttle_wait_s")) + wait;
            self.set("throttle_wait_s", float(waited));
        }
        Ok(true)
    }

    fn idle(&self) -> Duration {
        let idle = self.cfg.get("stream_idle_timeout_ms").and_then(Value::as_f64).unwrap_or(300_000.0);
        Duration::from_secs_f64((idle / 1000.0).max(0.001))
    }

    fn send_once(&mut self, token: Option<&str>, kind: &str) -> Result<Value, CallError> {
        let begun = Instant::now();
        self.req = None;
        self.summary.clear();
        self.pending_summaries.clear();
        self.response_started = false;
        let idle = self.idle();
        let provider = self.provider.clone();
        let session_id = text(self.meta.get("session_id")).to_string();
        let mut hooks = CallHooks {
            trace: &mut self.trace,
            req: &mut self.req,
            summary: &mut self.summary,
            pending: &mut self.pending_summaries,
            started: &mut self.response_started,
            compacting: self.summary_input.is_some(),
            turn: integer(self.meta.get("turn")),
            cancel: self.cancel.clone(),
            idle,
        };
        let mut summary_ends = vec![];
        let own = self.summary_input.as_ref();
        let mut request = Request {
            cfg: own.map_or(&self.cfg, |summary| &summary.cfg),
            prompt: own.map_or(self.prompt.as_str(), |_| compaction::SYSTEM),
            items: own.map_or(self.items.as_slice(), |summary| summary.items.as_slice()),
            tools: own.map_or(self.tools.as_slice(), |_| &[]),
            session_id: &session_id,
            home: &self.h,
            compacting: own.is_some(),
            request_ends: if own.is_some() { &mut summary_ends } else { &mut self.request_ends },
            cached: &mut self.cached,
            no_stream_options: &mut self.no_stream_options,
        };
        let result = provider.send(&mut request, token, kind, &mut hooks);
        if self.keepalive_off {
            self.cached = None;
        }
        let latency = begun.elapsed().as_secs_f64();
        let outcome = match &result {
            Err(why) => {
                let (class, status, code, error) = match why {
                    CallError::Http { status, body, .. } if body.is_empty() => {
                        ("HTTPStatusError", Some(*status), None, format!("HTTP {status}"))
                    }
                    CallError::Http { status, body, .. } => ("HTTPStatusError", Some(*status), None, body.clone()),
                    CallError::StreamFailure { code, body, .. } => ("StreamFailure", None, code.clone(), body.clone()),
                    CallError::StreamInterrupted(why) => ("StreamInterrupted", None, None, why.clone()),
                    CallError::Cut(class, error) => (*class, None, None, error.clone()),
                    CallError::Net(NetError::Timeout(why)) => ("TimeoutError", None, None, why.clone()),
                    CallError::Net(why) => ("URLError", None, None, why.message().to_string()),
                    CallError::Json(why) => ("JSONDecodeError", None, None, why.clone()),
                    CallError::Cancelled => ("Cancelled", None, None, String::new()),
                };
                json!({"latency_s": float(round(latency, 3)), "error_type": class, "status": status.map(i64::from),
                    "code": code, "error": error})
            }
            Ok(out) => {
                let mut fields = json!({"latency_s": float(round(latency, 3)), "status": or_null(out.get("status")),
                    "output": or_null(out.get("output")), "usage": or_null(out.get("usage"))});
                for key in ["incomplete_details", "refusal", "stop_reason"] {
                    if truthy(out.get(key)) {
                        fields[key] = out[key].clone();
                    }
                }
                fields
            }
        };
        if let Some(number) = self.req {
            self.trace.response(number, result.is_ok(), map(outcome));
        }
        let mut out = result?;
        out["_latency_s"] = float(latency);
        for summary in std::mem::take(&mut self.pending_summaries) {
            self.journal("reasoning", json!({"text": summary}));
        }
        Ok(out)
    }

    fn send_request(&mut self, token: Option<&str>, kind: &str) -> Result<Value, SendFail> {
        let limit = self.retry_limit("request_max_retries");
        let api_base = text(self.cfg.get("api_base")).to_string();
        let cancelled = |_: Interrupted| SendFail::Call(CallError::Cancelled);
        let mut attempt = 0;
        loop {
            self.check_cancel().map_err(cancelled)?;
            let (wait, reason, status, last) = match self.send_once(token, kind) {
                Ok(response) => return Ok(response),
                Err(CallError::Http { status, body, retry_after }) => {
                    let error = ModelError::new(status, body.clone());
                    // Some servers report an overflow as a 5xx; resending cannot make it fit.
                    let again = status >= 500 && !errors::non_retryable(error.code.as_deref()) && !error.overflow();
                    if !again || attempt == limit {
                        return Err(SendFail::Call(CallError::Http { status, body, retry_after }));
                    }
                    let wait = retry_after.unwrap_or_else(|| errors::retry_delay(attempt));
                    (wait, format!("HTTP {status}"), Some(status), error)
                }
                Err(CallError::Net(why)) => {
                    self.check_cancel().map_err(cancelled)?;
                    let problem = why.describe();
                    if matches!(why, NetError::Tls { cert: true, .. }) {
                        return Err(SendFail::Final(ModelError::new(0, problem)));
                    }
                    if errors::refused_here(&why, &api_base) && attempt + 1 >= errors::LOCAL_REFUSED_TRIES {
                        return Err(SendFail::Final(self.nothing_listens()));
                    }
                    if attempt == limit {
                        return Err(SendFail::Call(CallError::Net(why)));
                    }
                    (errors::retry_delay(attempt), problem.clone(), None, ModelError::new(0, problem))
                }
                Err(other) => return Err(SendFail::Call(other)),
            };
            if !self.backoff(wait, &reason, attempt, status, "request").map_err(cancelled)? {
                return Err(SendFail::Final(self.gave_up(last)));
            }
            attempt += 1;
        }
    }

    fn gave_up(&self, last: ModelError) -> ModelError {
        let error = ModelError { retried_s: self.retry_waited, ..last };
        self.log(&format!("model call failed after retrying for {:.0}s: {error}", self.retry_waited));
        error
    }

    fn nothing_listens(&self) -> ModelError {
        let base = text(self.cfg.get("api_base"));
        let place = match base.split_once("://") {
            Some((_, rest)) => rest.split(['/', '?', '#']).next().unwrap_or(""),
            None => base,
        };
        self.gave_up(ModelError::new(
            0,
            format!(
                "nothing is listening at {place} (the connection was refused). That address is on this machine: start \
                 the server there (a gateway such as LiteLLM, or Ollama), or point api_base at the right port. Not \
                 retried for longer, because waiting does not start a server"
            ),
        ))
    }

    /// A failed model call in words the person can act on: who answered, what it means, the service's own message,
    /// and what to do; the raw body stays in the call trace.
    fn failure_text(&self, error: &ModelError) -> String {
        static LINK: OnceLock<Regex> = OnceLock::new();
        let host = http::origin(text(self.cfg.get("api_base"))).map(|(_, host, _)| host).filter(|h| !h.is_empty());
        let host = host.as_deref().unwrap_or("the service");
        let mut detail = if error.status != 0 { errors::error_detail(&error.body) } else { error.body.clone() };
        // A sentence ends with a full stop, unless it ends with a link, which the stop would break when clicked.
        if !detail.ends_with(['.', '!', '?']) && !matches(&LINK, r"https?://\S+$", &detail) {
            detail.push('.');
        }
        let retried = match error.retried_s {
            waited if waited != 0.0 => format!(", still after retrying for {waited:.0}s"),
            _ => String::new(),
        };
        let status = error.status;
        match status {
            0 => format!("No answer from {host}{retried}: {detail}"),
            401 => match providers::key_env(&self.cfg, self.provider.name()) {
                // Nothing was sent to refuse: the provider's own key stays with the provider's own address.
                None => format!(
                    "{host} asked for an API key and none was sent (HTTP 401): {detail} Name the variable that holds \
                     the key for this address in \"api_key_env\" (config.json)."
                ),
                Some(env) => {
                    format!("{host} did not accept the API key (HTTP 401): {detail} Check the key in ${env}.")
                }
            },
            _ if status == 402 || error.code.as_deref() == Some("insufficient_quota") => {
                format!("{host} says the account has no credit or quota left (HTTP {status}): {detail}")
            }
            403 => format!("{host} refused the request (HTTP 403): {detail}"),
            404 => format!(
                "{host} does not know the model {} or the address (HTTP 404): {detail} Pick another model, or check \
                 api_base.",
                self.model()
            ),
            413 => format!("The request is too large for {host} (HTTP 413): {detail}"),
            429 => format!("{host} is limiting requests from this account (HTTP 429){retried}: {detail}"),
            200 => format!("{host} sent a reply that could not be read{retried}: {detail}"),
            _ if status >= 500 => format!("{host} is failing (HTTP {status}){retried}: {detail}"),
            _ => format!("{host} answered HTTP {status}: {detail}"),
        }
    }

    fn persistent(&self) -> bool {
        self.cfg.get("reasoning_effort").is_some_and(|effort| *effort == "persistent")
    }

    fn call_model(&mut self) -> Result<Value, CallFail> {
        let unavailable = || CallFail::Model(ModelError::new(0, PERSISTENT_UNAVAILABLE));
        if self.persistent() && !config::supports_persistent(&self.cfg) {
            return Err(unavailable());
        }
        let (mut unreadable, mut retries, mut connection_retries) = (0, 0, 0);
        let limit = self.retry_limit("stream_max_retries");
        let api_base = text(self.cfg.get("api_base")).to_string();
        self.retry_waited = 0.0;
        loop {
            self.check_cancel()?;
            let (token, kind) = self.credentials().map_err(CallFail::Key)?;
            if self.persistent() && kind != "api_key" {
                return Err(unavailable());
            }
            self.set("auth", json!(kind));
            let result = self.send_request(token.as_deref(), kind);
            self.check_cancel()?;
            let (last, reason, retry_after) = match result {
                Ok(response) => return Ok(response),
                Err(SendFail::Final(error)) => return Err(CallFail::Model(error)),
                Err(SendFail::Call(CallError::Cancelled)) => return Err(CallFail::Interrupted),
                Err(SendFail::Call(CallError::Json(why))) => {
                    let error =
                        ModelError::new(200, format!("the API returned a response that could not be parsed ({why})"));
                    unreadable += 1;
                    if unreadable > 1 {
                        return Err(CallFail::Model(error));
                    }
                    (error, "the response could not be read".to_string(), None)
                }
                Err(SendFail::Call(CallError::Http { status, body, retry_after })) => {
                    let error = ModelError::new(status, body);
                    if errors::non_retryable(error.code.as_deref()) {
                        return Err(CallFail::Model(error));
                    }
                    // HTTP 5xx has already used its request retries. Only server advice permits another batch.
                    let limited = matches!(error.code.as_deref(), Some("rate_limit_exceeded" | "rate_limit_error"));
                    let again = matches!(status, 408 | 409)
                        || (status == 429 && limited)
                        || ((status == 429 || status >= 500) && retry_after.is_some());
                    if !again {
                        return Err(CallFail::Model(self.gave_up(error)));
                    }
                    (error, format!("HTTP {status}"), retry_after)
                }
                Err(SendFail::Call(CallError::StreamFailure { code, body, retry_after })) => {
                    let status = if code.as_deref() == Some(errors::USAGE_LIMIT_CODE) { 429 } else { 200 };
                    let error = ModelError::new(status, body);
                    let busy = matches!(code.as_deref(), Some("server_overloaded" | "policy_capacity_unavailable"));
                    if errors::non_retryable(code.as_deref())
                        || errors::image_input_error(&error.body)
                        || error.overflow()
                        || (self.edited_pending && error.rejects_transcript_edit())
                        || (busy && retry_after.is_none())
                    {
                        return Err(CallFail::Model(error));
                    }
                    let code = code.as_deref().unwrap_or("None");
                    (error, format!("the stream failed ({code})"), retry_after)
                }
                Err(SendFail::Call(CallError::StreamInterrupted(_) | CallError::Cut(..))) => {
                    let reason = "the connection was cut before the reply was finished";
                    (ModelError::new(0, reason), reason.to_string(), None)
                }
                Err(SendFail::Call(CallError::Net(why))) => {
                    if errors::refused_here(&why, &api_base) {
                        return Err(CallFail::Model(self.nothing_listens()));
                    }
                    let error = ModelError::new(0, why.describe());
                    // Timeouts have a bounded stream budget; a lost network can recover without a new user turn.
                    let unbounded = self.cfg.get("unbounded_connection_retries").is_none_or(|v| truthy(Some(v)));
                    if why.connection_failure() && unbounded {
                        let wait = errors::CONNECTION_RETRY_DELAY_S * 2f64.powi(connection_retries.min(4) as i32);
                        if !self.backoff(wait.min(60.0), &error.body, connection_retries, None, "connection")? {
                            return Err(CallFail::Model(self.gave_up(error)));
                        }
                        connection_retries += 1;
                        continue;
                    }
                    let reason = error.body.clone();
                    (error, reason, None)
                }
            };
            let status = Some(last.status).filter(|status| *status != 0);
            let wait = retry_after.unwrap_or_else(|| errors::retry_delay(retries));
            if retries >= limit || !self.backoff(wait, &reason, retries, status, "stream")? {
                return Err(CallFail::Model(self.gave_up(last)));
            }
            retries += 1;
        }
    }

    /// The prices per token for a request with so many input tokens, or an empty object.
    fn rates(&self, input: i64) -> Value {
        let model = self.model();
        let own = self.cfg.get("pricing_per_token").filter(|prices| truthy(Some(prices))).cloned();
        let prices = own
            .or_else(|| pricing::lookup(&pricing::base_model(&model)).cloned())
            .or_else(|| pricing::cached(&model))
            .unwrap_or_else(|| json!({}));
        let above = prices.get("long_above").filter(|above| truthy(Some(above)));
        let above = above.map_or(pricing::LONG_CONTEXT_ABOVE, |above| integer(Some(above)));
        if truthy(prices.get("long")) && input > above { prices["long"].clone() } else { prices }
    }

    fn account(&mut self, resp: &Value, keepalive: bool) {
        let usage = &resp["usage"];
        let input = integer(usage.get("input_tokens"));
        let cached = integer(usage["input_tokens_details"].get("cached_tokens"));
        let written = integer(usage["input_tokens_details"].get("cache_write_tokens"));
        let output = integer(usage.get("output_tokens"));
        let reasoning = integer(usage["output_tokens_details"].get("reasoning_tokens"));
        let rates = self.rates(input);
        let cost = if truthy(Some(&rates)) {
            let rate = |name: &str| number(rates.get(name));
            let write = if rates.get("cache_write").is_some() { rate("cache_write") } else { rate("input") };
            let plain = (input - cached - written).max(0); // neither read from nor written to the cache
            Some(
                plain as f64 * rate("input")
                    + cached as f64 * rate("cached_input")
                    + written as f64 * write
                    + output as f64 * rate("output"),
            )
        } else {
            let reported = usage["cost_usd"].as_f64();
            if reported.is_none() {
                self.set("cost_known", json!(false));
            }
            reported
        };
        self.add("input_tokens", input);
        self.add("cached_tokens", cached);
        self.add("cache_write_tokens", written);
        self.add("output_tokens", output);
        self.add("reasoning_tokens", reasoning);
        let total = round(self.cost() + cost.unwrap_or(0.0), 6);
        self.set("cost_usd", float(total));
        let shown_cost = cost.map_or(Value::Null, |cost| float(round(cost, 6)));
        if keepalive {
            // Even a partial rewrite can cost more than many reads. Don't pay for another one.
            let hit = self.cached.as_ref().is_some_and(|kept| cached >= kept.tokens) && written == 0 && output == 0;
            if !hit {
                self.cached = None;
            }
            self.add("cache_keepalives", 1);
            let spent = round(number(self.meta.get("cache_keepalive_cost_usd")) + cost.unwrap_or(0.0), 6);
            self.set("cache_keepalive_cost_usd", float(spent));
            self.journal(
                "cache_keepalive",
                json!({"ok": true, "hit": hit, "input_tokens": input, "cached_tokens": cached,
                    "cache_write_tokens": written, "output_tokens": output, "cost_usd": shown_cost}),
            );
            return;
        }
        self.add("model_calls", 1);
        self.set("last_context_tokens", json!(input));
        self.context_est = None;
        let latency = number(resp.get("_latency_s"));
        let total = round(number(self.meta.get("model_latency_s")) + latency, 1);
        self.set("model_latency_s", float(total));
        let mut record = map(json!({"request": self.req, "model": or_null(resp.get("model")),
            "request_model": self.model()}));
        if self.summary_input.is_some() {
            record.insert("purpose".into(), json!("compaction"));
        }
        record.extend(map(json!({"status": or_null(resp.get("status")), "input_tokens": input,
            "cached_tokens": cached, "cache_write_tokens": written, "output_tokens": output,
            "reasoning_tokens": reasoning, "cost_usd": shown_cost, "latency_s": float(round(latency, 1)),
            "incomplete": or_null(resp.get("incomplete_details"))})));
        self.journal("model_call", Value::Object(record));
    }

    fn budget_stop(&self) -> Option<String> {
        let limit = self.cfg.get("max_cost_usd").filter(|limit| !limit.is_null())?;
        if !self.cost_known() {
            return Some(format!(
                "Cannot enforce max_cost_usd={}: past spending is unknown. Start a new session with known pricing \
                 (pricing_per_token) and a remaining budget. Setting prices now cannot recover past costs.",
                shown(Some(limit))
            ));
        }
        (self.cost() >= number(Some(limit))).then(|| format!("max_cost_usd={} reached", shown(Some(limit))))
    }

    fn request_fingerprint(&self) -> String {
        let model = or_null(self.cfg.get("model"));
        compaction::request_fingerprint(&model, self.provider.name(), &self.prompt, &self.tools)
    }

    fn context_tokens(&self) -> i64 {
        compaction::context_tokens(&self.meta, &self.items, &self.prompt, &self.tools, self.request_fingerprint())
    }

    /// Replace the older history by a summary: when the person turned that on, and as a last resort otherwise.
    /// Returns the transcript before, or None when nothing was replaced.
    fn compact_context(&mut self, force: bool) -> Result<Option<Rollback>, Stop> {
        let mut options = compaction::settings(&self.cfg);
        let enabled = truthy(options.get("enabled"));
        if !enabled {
            // A turn that overflows is lost anyway, and a model that keeps its own context short never gets there.
            // The person's start point is for turning compaction on.
            options.insert("threshold_tokens".into(), Value::Null);
        }
        let limit = compaction::threshold(&self.cfg, &options);
        if !force && limit.is_none() {
            return Ok(None);
        }
        let before = self.context_tokens();
        if !force && limit.is_some_and(|limit| before <= limit) {
            return Ok(None);
        }
        let Some(prepared) = compaction::prepare(&self.items, integer(options.get("keep_recent_tokens"))) else {
            return Ok(None);
        };
        self.check_cancel()?;
        // A follow-up may change the retained tail without changing the paid summary request at all.
        let summary_key = compaction::fingerprint(&json!([self.provider.name(), or_null(self.cfg.get("model")),
            or_null(self.cfg.get("api_base")), prepared.previous, prepared.history, prepared.prefix]));
        if self.meta.get("rejected_compaction").is_some_and(|key| *key == summary_key.as_str()) {
            return Ok(None);
        }
        let original = Rollback { items: self.items.clone(), edited_pending: self.edited_pending };
        let original_sha = self.transcript_sha.clone();
        let (last_context, context_est) = (or_null(self.meta.get("last_context_tokens")), self.context_est);
        let summary = self.summarize(&prepared);
        self.summary_input = None;
        self.set("last_context_tokens", last_context);
        self.context_est = context_est;
        self.save_meta()?;
        let failed = |agent: &Agent, why: &str| agent.journal("compaction_failed", json!({"error": why}));
        let summary = match summary {
            Ok(summary) => summary,
            Err(ToolFail::Interrupted) => return Err(Stop::Interrupted),
            Err(ToolFail::Failed(why)) => {
                // Keep the error out of model context; the person's original history remains authoritative.
                failed(self, &why);
                return Ok(None);
            }
        };
        self.check_cancel()?;
        let mut kept = prepared.kept;
        if [providers::ANTHROPIC, providers::RESPONSES].contains(&self.provider.name()) {
            // Signed thinking and encrypted reasoning belong to the prefix the summary replaced.
            self.provider.strip_reasoning(&mut kept);
        }
        let whole = format!("{}{summary}{}", compaction::PREFIX, compaction::SUFFIX);
        let mut replacement = vec![self.provider.user(&[json!({"type": "input_text", "text": whole})])];
        if self.persistent() {
            replacement.extend(latest_deadline(&original.items).filter(|deadline| !kept.contains(deadline)));
        }
        replacement.extend(kept);
        if summary.is_empty() || compaction::estimate_slice(&replacement) >= compaction::estimate_slice(&original.items)
        {
            failed(self, "the summary would not reduce the context");
            return Ok(None);
        }
        // A concurrent transcript edit must win over the summary of the old version.
        self.load_transcript_if_edited("before the call")?;
        if self.transcript_sha != original_sha {
            failed(self, "the transcript changed while summarizing; kept the edit");
            return Ok(None);
        }
        let turn = self.count("turn");
        let archive = self.out_dir.join(format!("compaction-{turn:04}-{}.json", &util::uuid()[..8]));
        util::write_atomic(&archive, pyjson::to_string_items_file(&original.items).as_bytes())?;
        self.trace.edit(turn, "compaction", &original.items, &replacement);
        self.summary_key = summary_key;
        let new_items = replacement.len();
        self.items = replacement;
        self.request_ends.clear();
        self.meta.remove("compaction_usage");
        self.context_est = Some(self.context_tokens());
        self.edited_pending = true;
        self.save_transcript(true)?;
        self.save_meta()?;
        let reason = if force { "overflow" } else if enabled { "threshold" } else { "fallback" };
        self.journal(
            "compaction",
            json!({"tokens_before": before, "estimated_tokens_after": self.context_est,
                "old_items": original.items.len(), "new_items": new_items, "archive": archive.to_string_lossy().into_owned(),
                "reason": reason, "fallback": !enabled}),
        );
        Ok(Some(original))
    }

    /// The summary of what `prepared` leaves out, from one request, or from two when the cut is inside a task.
    fn summarize(&mut self, prepared: &compaction::Prepared) -> Result<String, ToolFail> {
        let mut parts = vec![];
        for split in [false, true] {
            let (messages, previous) =
                if split { (&prepared.prefix, "") } else { (&prepared.history, prepared.previous.as_str()) };
            if messages.is_empty() && previous.is_empty() {
                continue;
            }
            // A split summary can have spent the budget on its first part.
            if let Some(reason) = self.budget_stop() {
                return Err(ToolFail::Failed(reason));
            }
            let content = compaction::prompt(messages, self.provider.name(), previous, split);
            let items = vec![self.provider.user(&[json!({"type": "input_text", "text": content})])];
            let mut cap = match integer(self.cfg.get("max_output_tokens")) {
                0 => 16384,
                cap => cap,
            };
            let window = integer(self.cfg.get("context_window"));
            if window != 0 {
                let own = compaction::estimate_slice(&items) + compaction::estimate(&json!(compaction::SYSTEM));
                cap = cap.min(window - own - 1024);
            }
            if cap < 256 {
                return Err(ToolFail::Failed("not enough context space to generate a summary".into()));
            }
            let mut extra = self.cfg.get("request_extra").and_then(Value::as_object).cloned().unwrap_or_default();
            for key in "tools tool_choice parallel_tool_calls messages input system instructions max_tokens \
                        max_completion_tokens max_output_tokens response_format text"
                .split_whitespace()
            {
                extra.remove(key);
            }
            let mut cfg = self.cfg.clone();
            cfg.extend(map(json!({"max_output_tokens": cap, "mid_turn_steering": "off", "parallel_tool_calls": true,
                "request_extra": extra})));
            self.summary_input = Some(SummaryInput { cfg, items });
            let resp = match self.call_model() {
                Ok(resp) => resp,
                Err(CallFail::Interrupted) => return Err(ToolFail::Interrupted),
                Err(CallFail::Model(error)) => return Err(ToolFail::Failed(self.failure_text(&error))),
                Err(CallFail::Key(why)) => return Err(ToolFail::Failed(why)),
            };
            self.account(&resp, false);
            let (_, calls, reply) = self.provider.digest(&resp, false);
            let output = resp["output"].as_array().map_or(&[][..], Vec::as_slice);
            let whole = resp["status"] == "completed"
                && calls.is_empty()
                && !strip(&reply).is_empty()
                && !truthy(resp.get("refusal"))
                && resp["stop_reason"] != "refusal"
                && !output.iter().any(|item| refuses(item.get("content")));
            if !whole {
                let why = "the summary was empty, incomplete, refused, or contained tool calls";
                return Err(ToolFail::Failed(why.into()));
            }
            parts.push(format!("{}{}", if split { "## Current Task (Early Messages)\n" } else { "" }, strip(&reply)));
        }
        Ok(parts.join("\n\n"))
    }

    // ---- tools ------------------------------------------------------------------------------------------------- //

    fn out_path(&self, k: usize) -> PathBuf {
        self.out_dir.join(format!("t{:03}_c{k}.txt", self.count("turn")))
    }

    /// The variables that a command gets.
    fn environment(&self) -> Vec<(OsString, OsString)> {
        let lossy = |text: &OsString| text.to_string_lossy().into_owned();
        let own: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let texts: BTreeMap<String, String> = own.iter().map(|(name, value)| (lossy(name), lossy(value))).collect();
        let mut kept = shellenv::filter_env(&texts, self.cfg.get("shell_environment_policy"));
        kept.insert("FREEHAND_SESSION".into(), self.h.to_string_lossy().into_owned());
        let mut all = vec![];
        for (name, value) in own {
            if let Some(text) = kept.remove(&lossy(&name)) {
                // A value that isn't UTF-8 goes on as it is.
                let same = text == lossy(&value);
                all.push((name, if same { value } else { text.into() }));
            }
        }
        all.extend(kept.into_iter().map(|(name, value)| (name.into(), value.into())));
        all
    }

    fn tool_bash(&mut self, args: &Value, k: usize) -> Result<String, ToolFail> {
        let failed = |error: &io::Error, path: &str| ToolFail::Failed(errors::python_error(error, Some(path)));
        let command = text(args.get("command")).to_string();
        let raw_timeout = match args.get("timeout_s").filter(|given| !given.is_null()) {
            Some(given) => given.clone(),
            None => self.cfg.get("bash_timeout_s").filter(|own| truthy(Some(own))).cloned().unwrap_or(json!(120)),
        };
        let seconds = match &raw_timeout {
            Value::Bool(yes) => Some(f64::from(u8::from(*yes))),
            Value::String(text) => strip(text).parse().ok(),
            other => other.as_f64(),
        };
        let Some(seconds) = seconds.filter(|seconds: &f64| !seconds.is_nan()) else {
            return Ok(format!(
                "bash: timeout_s must be a number of seconds, got {}; the command was not run",
                util::clip(&pyjson::dumps(&raw_timeout), 200)
            ));
        };
        if seconds.is_infinite() {
            return Err(ToolFail::Failed("OverflowError: cannot convert float infinity to integer".into()));
        }
        let timeout = seconds as i64;
        if !(1..=86400).contains(&timeout) {
            return Ok(format!(
                "bash: timeout_s must be between 1 and 86400 seconds, got {timeout}; the command was not run"
            ));
        }
        let folder = match text(self.cfg.get("workdir")) {
            "" => "/app",
            own => own,
        };
        let folder = folder.to_string();
        make_folders(Path::new(&folder)).map_err(|(why, path)| failed(&why, &path))?;
        let environment = self.environment();
        let outfile = self.out_path(k);
        let out_name = outfile.to_string_lossy().into_owned();
        let begun = Instant::now();
        let shell = util::which("bash").or_else(|| util::which("sh"));
        let shell = shell.map_or("bash".to_string(), |path| path.to_string_lossy().into_owned());
        let head = format!("$ {command}\n");
        let mut file = File::create(&outfile).map_err(|why| failed(&why, &out_name))?;
        file.write_all(head.as_bytes()).map_err(|why| ToolFail::Failed(errors::python_error(&why, None)))?;
        let nothing = File::open("/dev/null").map_err(|why| failed(&why, "/dev/null"))?;
        self.check_cancel()?;
        let words = [shell.clone(), "-lc".into(), command.clone()];
        let session = session::start(&words, &environment, Some(Path::new(&folder)), &[&nothing, &file, &file])
            .map_err(|fault| failed(&fault.why, if fault.folder { &folder } else { &shell }))?;
        drop(file);
        let waited = self.wait_command(&session, timeout as u64);
        let lost = |why: io::Error| ToolFail::Failed(errors::python_error(&why, None));
        let (code, killed) = match waited {
            Ok(Waited::Ended(code)) => (code, false),
            Ok(Waited::TimeUp) => {
                session.signal_all(SIGKILL).map_err(lost)?;
                (session.wait().map_err(lost)?, true)
            }
            // The turn ends, and the output is not shown to the model.
            Err(why) => {
                let _ = session.signal_all(SIGKILL);
                let _ = session.wait();
                return Err(why);
            }
        };
        let seconds = begun.elapsed().as_secs_f64();
        let whole = read_output(&outfile, &out_name).map_err(|why| failed(&why, &out_name))?;
        let shown = whole.strip_prefix(&head).unwrap_or(&whole);
        self.add("bash_calls", 1);
        self.journal(
            "tool_result",
            json!({"tool": "bash", "exit_code": code, "killed": killed, "duration_s": float(round(seconds, 1)),
                "chars": characters(shown), "output": out_name}),
        );
        let limit = match integer(self.cfg.get("tool_output_max_chars")) {
            0 => 40000,
            limit => limit,
        };
        let shown = truncate_middle(shown, limit, &out_name);
        let tail =
            if killed { format!("[killed after {timeout}s timeout]") } else { format!("[exit {code}, {seconds:.1}s]") };
        if strip(&shown).is_empty() {
            return Ok(tail);
        }
        Ok(format!("{}\n{tail}", shown.trim_end_matches('\n')))
    }

    fn wait_until(&self, session: &Session, end: Instant) -> Result<Waited, ToolFail> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let status = session.wait_for(left.min(TICK));
            if let Some(code) = status.map_err(|why| ToolFail::Failed(errors::python_error(&why, None)))? {
                return Ok(Waited::Ended(code));
            }
            self.check_cancel()?;
            if left.is_zero() {
                return Ok(Waited::TimeUp);
            }
        }
    }

    /// Waits for a command. On Claude, a wait that is longer than the prompt cache's five minutes would make the next
    /// call write the whole context again, so meanwhile this refreshes the cache while that is cheaper.
    fn wait_command(&mut self, session: &Session, timeout: u64) -> Result<Waited, ToolFail> {
        let deadline = Instant::now() + Duration::from_secs(timeout);
        let interval = number(self.cfg.get("cache_keepalive_s").filter(|own| own.is_number()));
        let rates = self.rates(self.count("last_context_tokens"));
        let read = number(rates.get("cached_input"));
        let write = number(rates.get("cache_write").or(rates.get("input")));
        let tokens = match &self.cached {
            Some(cached) if 0.0 < interval && interval < 300.0 && 0.0 < read && read < write => cached.tokens as f64,
            _ => return self.wait_until(session, deadline),
        };
        // A refresh is only useful while its cost is less than the write it can save.
        let stop_at = self.cost() + tokens * (write - read);
        let budget = self.cfg.get("max_cost_usd").filter(|budget| truthy(Some(budget))).and_then(Value::as_f64);
        let most = self.cfg.get("cache_keepalive_max").and_then(Value::as_i64).unwrap_or(200);
        for _ in 0..most {
            let Some(started) = self.cached.as_ref().map(|cached| cached.started) else { break };
            let due = started + Duration::from_secs_f64(interval);
            if due >= deadline {
                break;
            }
            if let Waited::Ended(code) = self.wait_until(session, due)? {
                return Ok(Waited::Ended(code));
            }
            let after = self.cost() + tokens * read;
            // Once the cache has expired, refreshing would buy another write.
            let expired = started.elapsed() >= Duration::from_secs(300);
            if after >= stop_at || budget.is_some_and(|budget| after > budget) || expired || Instant::now() >= deadline {
                break;
            }
            self.refresh_cache(session, deadline)?;
        }
        self.wait_until(session, deadline)
    }

    /// Only this thread updates the session. A stalled request must never delay killing the process.
    fn refresh_cache(&mut self, session: &Session, deadline: Instant) -> Result<(), ToolFail> {
        let Some(cached) = &mut self.cached else { return Ok(()) };
        cached.started = Instant::now();
        let (cfg, wire) = (self.cfg.clone(), cached.wire.clone());
        let token = self.credentials().ok().and_then(|(token, _)| token);
        let stop = Arc::new(AtomicBool::new(false));
        let mut hooks = Unseen { cancel: stop.clone(), idle: self.idle().min(Duration::from_secs(30)) };
        let worker = token.map(|token| {
            std::thread::spawn(move || Anthropic::keepalive(&cfg, &wire, &token, &mut hooks))
        });
        let mut answer = None;
        if let Some(worker) = worker {
            while !worker.is_finished() {
                let ended = matches!(self.wait_until(session, Instant::now() + TICK), Ok(Waited::Ended(_)));
                if ended || self.check_cancel().is_err() || Instant::now() >= deadline {
                    stop.store(true, Ordering::Relaxed);
                    let _ = worker.join();
                    self.cached = None;
                    return Ok(());
                }
            }
            answer = worker.join().ok();
        }
        match answer {
            Some(Ok(usage)) => self.account(&json!({"usage": usage}), true),
            other => {
                let status = match other {
                    Some(Err(CallError::Http { status, .. })) => Some(status),
                    _ => None,
                };
                self.cached = None;
                self.keepalive_off = matches!(status, Some(400 | 404 | 422));
                self.journal("cache_keepalive", json!({"ok": false, "status": status.map(i64::from)}));
            }
        }
        Ok(())
    }

    // ---- loop -------------------------------------------------------------------------------------------------- //

    fn status_line(&self) -> String {
        let cost = if self.cost_known() { format!(" | ${:.2}", self.cost()) } else { String::new() };
        let window = match integer(self.cfg.get("context_window")) {
            0 => String::new(),
            window => format!(" / {}", thousands(window)),
        };
        format!(
            "[harness] turn {} | context {}{window} tokens | total in {} (cached {}) out {}{cost} | {:.1} min elapsed",
            self.count("turn"),
            thousands(self.count("last_context_tokens")),
            thousands(self.count("input_tokens")),
            thousands(self.count("cached_tokens")),
            thousands(self.count("output_tokens")),
            (util::now() - number(self.meta.get("t0"))) / 60.0
        )
    }

    fn finish(&mut self, status: &str, summary: &str) -> io::Result<()> {
        self.set("status", json!(status));
        self.set("finish_summary", json!(summary));
        fs::write(&self.log_dir.join("result.md"), format!("# {status}\n\n{summary}\n"))?;
        self.journal("finish", json!({"status": status, "summary": util::clip(summary, 2000)}));
        self.save_transcript(true)?;
        self.save_meta()?;
        let cost = if self.cost_known() { format!("${:.2}", self.cost()) } else { "cost unknown".into() };
        self.log(&format!("finished: {status} after {} turns, {cost}", self.count("turn")));
        Ok(())
    }

    /// Load state, config and prompt. Returns whether an earlier run of this session was resumed.
    fn start(&mut self) -> Result<bool, Stop> {
        let resumed = self.load_state()?;
        self.loaded.store(true, Ordering::Relaxed);
        self.load_config()?;
        let name = self.cfg.get("provider").and_then(Value::as_str).filter(|name| !name.is_empty());
        self.provider = providers::get(name).map_err(Stop::Broken)?;
        self.load_prompt()?;
        self.set("src_hash", json!(sha_hex(crate::USER_AGENT.as_bytes())));
        if resumed {
            self.repair_tool_pairs()?;
        }
        Ok(resumed)
    }

    /// Work on task.md until the model replies without a tool call or a stop condition is reached.
    pub fn run(&mut self) -> Result<i32, Stop> {
        let lock = self.state_dir.join("session.lock");
        // A program that was killed just as it started a command leaves the lock to the new process for a moment.
        let Some(_lock) = FileLock::exclusive_soon(&lock)? else {
            let name = self.h.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            return Err(Stop::Busy(format!("session {name} is already running in another process")));
        };
        if self.start()? {
            self.log(&format!("resumed at turn {} ({} items)", self.count("turn"), self.items.len()));
        } else {
            let task = match fs::read_to_string(&self.h.join("task.md")) {
                Err(why) if why.kind() == io::ErrorKind::NotFound => "No task given.".to_string(),
                other => util::newlines(&other?),
            };
            self.items = vec![self.provider.user(&[json!({"type": "input_text", "text": task})])];
            self.save_transcript(true)?;
            self.log(&format!(
                "start: model={} effort={} api={}",
                self.model(),
                shown(self.cfg.get("reasoning_effort")),
                shown(self.cfg.get("api_base"))
            ));
        }
        let (status, summary) = self.run_turn()?;
        self.finish(status, &summary)?;
        Ok(i32::from(["error", "stopped_usage_limit"].contains(&status)))
    }

    fn context_full(&self) -> (&'static str, String) {
        let window = match integer(self.cfg.get("context_window")) {
            0 => String::new(),
            window => format!(" of {}", thousands(window)),
        };
        let last = thousands(self.count("last_context_tokens"));
        let text = format!(
            "the context no longer fits the model's window{window} tokens (last request: {last} tokens before this turn)"
        );
        ("context_full", text)
    }

    /// What a turn does about a call that failed for good: its last status, or None to try again.
    fn recover(
        &mut self,
        error: &ModelError,
        rollback: &mut Option<Rollback>,
    ) -> Result<Option<(&'static str, String)>, Stop> {
        static CLOCK: OnceLock<Regex> = OnceLock::new();
        static EFFORT: OnceLock<Regex> = OnceLock::new();
        static IMAGE: OnceLock<Regex> = OnceLock::new();
        static REASONING: OnceLock<Regex> = OnceLock::new();
        static CONTEXT: OnceLock<Regex> = OnceLock::new();
        let status = error.status;
        if self.persistent() {
            if error.code.as_deref() == Some("reasoning_deadline_exceeded") {
                return Ok(Some(("error", DEADLINE_EXPIRED.into())));
            }
            if matches!(status, 200 | 400 | 422)
                && matches(&CLOCK, r"(?i)persistent|clock|reasoning_deadline", &error.body)
            {
                return Ok(Some(("error", format!("Persistent reasoning was rejected: {}", self.failure_text(error)))));
            }
        }
        // An effort validation error cannot be repaired by rewriting the conversation or dropping thinking.
        if status == 400 && matches(&EFFORT, r"(?i)\beffort\b|\breasoning_effort\b", &error.body) {
            return Ok(Some(("error", self.failure_text(error))));
        }
        if error.overflow() {
            if rollback.is_none() {
                *rollback = self.compact_context(true)?;
                if rollback.is_some() {
                    return Ok(None);
                }
            }
            return Ok(Some(self.context_full()));
        }
        // Only a manual edit should revert immediately. A compacted tail may just need the same image, tool-pair or
        // reasoning repair as an ordinary request, without paying for a new summary.
        if rollback.is_none()
            && self.edited_pending
            && error.rejects_transcript_edit()
            && self.state_dir.join("transcript.last_good.json").is_file()
        {
            self.items = self.last_good()?;
            self.items.append(&mut self.edit_tail);
            let reason =
                if matches!(status, 400 | 422) { format!("HTTP {status}") } else { "stream validation".to_string() };
            let body = util::clip(&error.body, 1500);
            self.append_note(&format!(
                "[harness] the API rejected your edited transcript ({reason}); the last accepted transcript was \
                 restored. Error: {body}"
            ));
            self.journal("transcript_revert", json!({"error": body}));
            self.edited_pending = false;
            self.save_transcript(true)?;
            self.save_meta()?;
            return Ok(None);
        }
        if status == 400 && errors::unpaired(&error.body) && self.repair_tool_pairs()? > 0 {
            return Ok(None);
        }
        let asked = matches!(status, 400 | 422);
        let about_image = (asked && matches(&IMAGE, r"(?i)\b(?:image|vision|multimodal)\b", &error.body))
            || ((asked || status == 200) && errors::image_input_error(&error.body));
        if about_image && self.provider.strip_images(&mut self.items) > 0 {
            // A rejected image poisons every later request, also after a restart: drop the attachments and keep going
            // rather than losing the run. strip_images leaves a marker in place of each image.
            let body = util::clip(&error.body, 1000);
            if asked {
                self.append_note(&format!(
                    "[harness] the API rejected an attached image (HTTP {status}), so every image attached so far was \
                     removed from your transcript. Inspect such files with bash before viewing them. Error: {body}"
                ));
            }
            self.journal("image_strip", json!({"error": body}));
            self.save_transcript(true)?;
            self.save_meta()?;
            return Ok(None);
        }
        if status == 400
            && matches(&REASONING, r"(?i)reasoning|encrypted|thinking|signature|thought", &error.body)
            && self.provider.strip_reasoning(&mut self.items) > 0
        {
            // Encrypted reasoning only verifies for the model that produced it.
            let body = util::clip(&error.body, 1000);
            self.append_note(&format!(
                "[harness] the API rejected earlier reasoning items (HTTP 400), so they were removed from your \
                 transcript. Error: {body}"
            ));
            self.journal("reasoning_strip", json!({"error": body}));
            self.save_transcript(true)?;
            self.save_meta()?;
            return Ok(None);
        }
        if error.rejects_transcript_edit() {
            if let Some(before) = rollback.take() {
                // Retrying the restored, over-threshold history would pay for the same summary again.
                self.set("rejected_compaction", json!(self.summary_key));
                self.items = before.items;
                self.edited_pending = before.edited_pending;
                if !self.edited_pending {
                    self.edit_tail.clear();
                }
                self.context_est = Some(self.context_tokens());
                let body = util::clip(&error.body, 1500);
                self.journal("transcript_revert", json!({"reason": "compaction", "error": body}));
                self.save_transcript(true)?;
                self.save_meta()?;
                let text = format!(
                    "The service rejected the compacted conversation. Restored the original and stopped to avoid \
                     repeated summary charges. {}",
                    self.failure_text(error)
                );
                return Ok(Some(("error", text)));
            }
        }
        if error.code.as_deref() == Some(errors::USAGE_LIMIT_CODE) {
            let text = "Usage limit reached on your ChatGPT plan (or on Freehand's share of it). Manage usage: \
                        https://chatgpt.com/settings/usage";
            return Ok(Some(("stopped_usage_limit", text.into())));
        }
        let pattern = concat!(
            r"(?i)context (length|window)|maximum context|prompt is too long|input token count.*exceeds|",
            r"exceeded the model's context size",
        );
        if error.code.as_deref() == Some("context_length_exceeded") || matches(&CONTEXT, pattern, &error.body) {
            return Ok(Some(self.context_full()));
        }
        Ok(Some(("error", self.failure_text(error))))
    }

    /// Runs one tool call, and appends its result.
    fn run_call(&mut self, call: Call, k: usize) -> Result<(), Stop> {
        self.check_cancel()?;
        let Call { call_id, name, arguments, invalid } = call;
        let arguments = if arguments.is_empty() { "{}" } else { arguments.as_str() };
        let (args, refused) = match rattlehand_json::from_str(arguments) {
            Err(why) => (json!({}), Some(format!("{name}: arguments are not valid JSON ({why})"))),
            Ok(args) => {
                let refused = invalid.filter(|why| !why.is_empty()).or_else(|| config::invalid_arguments(&name, &args));
                (args, refused)
            }
        };
        self.add("tool_calls", 1);
        // Whole, since a replay and the trace need it.
        self.journal("tool_call", json!({"tool": name, "args": pyjson::to_string(&args, pyjson::UNICODE)}));
        let result = match refused {
            Some(why) => why,
            None if name == "bash" => match self.tool_bash(&args, k) {
                Ok(result) => result,
                Err(ToolFail::Interrupted) => return Err(Stop::Interrupted),
                Err(ToolFail::Failed(why)) => {
                    // A tool error is the model's to see, not a crash.
                    let result = format!("{name}: the tool call failed ({why})");
                    self.journal("tool_error", json!({"tool": name, "error": util::clip(&result, 3000)}));
                    result
                }
            },
            None => format!("unknown tool {name}"),
        };
        self.items.push(self.provider.tool_result(&call_id, &result));
        Ok(())
    }

    /// Call the model and run its tools until it replies without a tool call or a stop condition is reached. Returns
    /// the status, and the reply or the reason.
    fn run_turn(&mut self) -> Result<(&'static str, String), Stop> {
        config::settle(&mut self.cfg).map_err(Stop::Broken)?;
        let persistent = self.persistent();
        let mut deadline = if persistent { latest_deadline(&self.items) } else { None };
        // Turn numbers go on over a session, while each run has its own budget of turns.
        let start_turn = self.count("turn");
        let mut empty_replies = 0;
        let mut reminder =
            (self.cfg.get("progress_updates") == Some(&Value::Bool(true))).then(progress::Reminder::default);
        let mut rollback: Option<Rollback> = None;
        loop {
            let most = match integer(self.cfg.get("max_turns")) {
                0 => 1_000_000_000,
                most => most,
            };
            if self.count("turn") - start_turn >= most {
                return Ok(("stopped_max_turns", format!("max_turns={} reached", shown(self.cfg.get("max_turns")))));
            }
            if let Some(reason) = self.budget_stop() {
                return Ok(("stopped_max_cost", reason));
            }
            self.check_cancel()?;
            self.load_transcript_if_edited("before the call")?;
            if deadline.is_some() && latest_deadline(&self.items) != deadline {
                let text = "The edited transcript changed the Persistent deadline. Restore it to continue.";
                return Ok(("error", text.into()));
            }
            // Older histories and offline edits may still refer to local files. Freeze them before the first send.
            let frozen = self.capture();
            if frozen != self.items {
                self.items = frozen;
                self.save_transcript(true)?;
            }
            self.flush_notes();
            self.add("turn", 1);
            if rollback.is_none() {
                rollback = self.compact_context(false)?;
            }
            if let Some(reason) = self.budget_stop() {
                return Ok(("stopped_max_cost", reason));
            }
            if let Some((note, sent)) = reminder.as_mut().and_then(|own| own.note().map(|note| (note, own.sent))) {
                self.append_note(note);
                self.journal("progress_reminder", json!({"count": sent}));
                self.save_transcript(true)?;
            }
            let checkpoint =
                compaction::enabled(&self.cfg).then(|| compaction::usage_checkpoint(&self.items, self.request_fingerprint()));
            let resp = match self.call_model() {
                Ok(resp) => resp,
                Err(CallFail::Interrupted) => return Err(Stop::Interrupted),
                Err(CallFail::Key(why)) => return Ok(("error", why)),
                Err(CallFail::Model(error)) => match self.recover(&error, &mut rollback)? {
                    Some(end) => return Ok(end),
                    None => continue,
                },
            };
            self.meta.remove("rejected_compaction");
            self.edited_pending = false; // the API accepted what we sent
            self.edit_tail.clear();
            self.account(&resp, false);
            rollback = None;
            if let Some(mut checkpoint) = checkpoint {
                checkpoint["tokens"] = or_null(self.meta.get("last_context_tokens"));
                self.set("compaction_usage", checkpoint);
            }
            if let Some(refused) = self.handle_refusal(&resp) {
                self.save_transcript(true)?;
                self.save_meta()?;
                return Ok(("stopped_refusal", refused));
            }
            if persistent && resp["incomplete_details"]["reason"] == "reasoning_deadline_exceeded" {
                return Ok(("error", DEADLINE_EXPIRED.into()));
            }
            let keep = self.cfg.get("keep_reasoning_items").is_none_or(|keep| truthy(Some(keep)));
            let (new_items, calls, reply) = self.provider.digest(&resp, persistent || keep);
            // Reasoning that the API dropped, for example after an edit.
            let dropped = or_null(resp.get("input_transformations"));
            if truthy(Some(&dropped)) {
                self.journal("input_transformations", json!({"entries": dropped}));
            }
            if persistent {
                deadline = latest_deadline(&new_items).or(deadline);
                if deadline.is_none() {
                    let text = "No Persistent deadline returned. Check whether this connection supports it.";
                    return Ok(("error", text.into()));
                }
            }
            let reasoning_ids = |items: &[Value]| -> Vec<String> {
                let own = items.iter().filter(|it| it["type"] == "reasoning");
                own.filter_map(|it| it["id"].as_str().map(str::to_string)).collect()
            };
            let incomplete = resp["status"] == "incomplete";
            if calls.is_empty() && strip(&reply).is_empty() && !incomplete {
                // A completed request can still contain no answer. Retry without adding empty assistant turns or extra
                // harness notes to the context; the trace and usage keep every attempt.
                empty_replies += 1;
                let kept: Vec<Value> =
                    new_items.into_iter().filter(|item| persistent || item["role"] == "user").collect();
                let ids = reasoning_ids(&kept);
                self.items.extend(kept);
                // The retry must honor input removals, but not drop what this response added.
                self.provider.prune(&mut self.items, &dropped, &ids);
                self.save_transcript(true)?;
                self.save_meta()?;
                if empty_replies >= 3 {
                    let text = "the model returned no assistant text or tool calls in 3 consecutive responses; no \
                                final answer was received";
                    return Ok(("error", text.into()));
                }
                self.log(&format!(
                    "model returned no assistant text or tool calls; retrying in {}s ({empty_replies}/2)",
                    util::fmt_g(errors::RETRY_DELAY_S)
                ));
                self.sleep(errors::RETRY_DELAY_S)?;
                continue;
            }
            empty_replies = 0;
            if let Some(reminder) = &mut reminder {
                reminder.observe(&reply);
            }
            let ids = reasoning_ids(&new_items);
            self.items.extend(new_items);
            if incomplete {
                let details = pyjson::dumps(&or_null(resp.get("incomplete_details")));
                self.notes.push(format!("[harness] the model response was cut off: {details}"));
            }
            if !reply.is_empty() {
                self.journal("assistant", json!({"text": reply}));
            }
            let count = calls.len();
            for (k, call) in calls.into_iter().enumerate() {
                self.run_call(call, k + 1)?;
            }
            self.load_transcript_if_edited("mid-turn")?; // edited through bash during this turn: keep the edit
            self.provider.prune(&mut self.items, &dropped, &ids);
            self.flush_notes(); // so transcript.json is exactly what the next call sends
            if self.cfg.get("status_line").is_none_or(|own| truthy(Some(own))) {
                let line = self.status_line();
                self.append_note(&line);
            }
            self.save_transcript(true)?;
            self.save_meta()?;
            let line = self.status_line();
            self.log(&format!("{} | {count} tool calls | {} items", &line[10..], self.items.len()));
            // A reply cut off by the output limit is not the model's decision to stop: it gets another call.
            if count == 0 && !incomplete {
                return Ok(("done", reply));
            }
        }
    }

    /// Record in the session that the program failed.
    fn crashed(&mut self, why: &str) {
        let why = format!("{why}\n");
        self.log(&format!("crash:\n{why}"));
        self.set("status", json!("error"));
        self.add("crashes", 1);
        self.set("finish_summary", json!(CRASHED));
        if self.loaded.load(Ordering::Relaxed) {
            let _ = self.save_transcript(false).and_then(|()| self.save_meta());
        }
        let _ = fs::write(&self.state_dir.join("last_error.txt"), &why);
    }
}

const CRASHED: &str = "harness process crashed; see .state/last_error.txt";

/// The output of a command, without the middle of a very long one.
fn read_output(path: &Path, name: &str) -> io::Result<String> {
    const END: u64 = 2_000_000;
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut raw = vec![];
    if size <= 2 * END {
        file.read_to_end(&mut raw)?;
    } else {
        raw.resize(END as usize, 0);
        file.read_exact(&mut raw)?;
        let left_out = size - 2 * END;
        raw.extend_from_slice(format!("\n…[{left_out} bytes omitted here; full output: {name}]…\n").as_bytes());
        file.seek(SeekFrom::Start(size - END))?;
        file.read_to_end(&mut raw)?;
    }
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// What a panic leaves in the session. It ends the program at once and nothing in memory can be saved, so this
/// changes what is on disk.
fn record_panic(state_dir: &Path, loaded: bool, why: &str) {
    let _ = fs::write(&state_dir.join("last_error.txt"), why);
    let path = state_dir.join("meta.json");
    if let (true, Ok(Value::Object(mut meta))) = (loaded, util::read_json(&path)) {
        let crashes = integer(meta.get("crashes")) + 1;
        meta.extend(map(json!({"status": "error", "crashes": crashes, "finish_summary": CRASHED})));
        let _ = util::write_json(&path, &Value::Object(meta));
    }
}

/// Runs the session in `root` to its end, and gives the program's exit code: 1 for an error, 2 when another process
/// runs the session. `cancel` is for an interrupt.
pub fn run_session(root: &Path, cancel: Arc<AtomicBool>) -> i32 {
    let loaded = Arc::new(AtomicBool::new(false));
    let (state_dir, seen) = (root.join(".state"), loaded.clone());
    std::panic::set_hook(Box::new(move |info| {
        let why = info.to_string();
        eprintln!("crash:\n{why}");
        record_panic(&state_dir, seen.load(Ordering::Relaxed), &why);
    }));
    let mut agent = match Agent::new(root, cancel, loaded) {
        Ok(agent) => agent,
        Err(why) => {
            eprintln!("cannot use {}: {why}", root.display());
            return 1;
        }
    };
    match agent.run() {
        Ok(code) => code,
        Err(Stop::Busy(why)) => {
            // Another process owns the session. Its files are current; this process loaded nothing to save.
            agent.log(&format!("not started: {why}"));
            2
        }
        Err(Stop::Interrupted) => {
            agent.crashed("interrupted (SIGINT)");
            1
        }
        Err(Stop::Broken(why)) => {
            agent.crashed(&why);
            1
        }
    }
}
