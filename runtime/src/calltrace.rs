//! A lossless record of what the model was sent and what came back, cheap enough to keep for every call.
//!
//! The trace lives outside every directory the model reads or edits (`trace_dir`): it holds the context the model
//! removed. Two files, the same as the Python Freehand writes:
//!
//!   blobs.jsonl      every distinct JSON value once, keyed by the sha256 of its JSON: {"h": ..., "v": ...}
//!   requests.jsonl   per attempt to call the model a request line and then its outcome; per context edit the hashes
//!                    it removed and added; notes such as a streamed reasoning summary.
//!
//! A request is its frame (everything but the item list) with the item list put back under `key`; the list is the
//! first `keep` items of the previous request's list followed by `add`. `sha` is the sha256 of Python's
//! `json.dumps(request)`, so a rebuilt request can be checked.

use crate::pyjson::{self, COMPACT};
use crate::util::{self, round};
use rattlehand_json::{json, Map, Value};
use crate::sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};

pub const HOLE: &str = "<items>";

/// Where the trace of a run rooted at `root` goes: beside it, never inside. A Freehand session
/// ($FREEHAND_HOME/sessions/<id>) uses $FREEHAND_HOME/trace/<id>; anything else a hidden sibling, .<name>.trace.
pub fn trace_dir(root: &Path) -> PathBuf {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let parent = root.parent().unwrap_or_else(|| Path::new("/"));
    if parent.file_name().map(|n| n == "sessions").unwrap_or(false) {
        return parent.parent().unwrap_or(parent).join("trace").join(name);
    }
    parent.join(format!(".{name}.trace"))
}

fn sha(text: &str) -> String {
    util::sha_hex(text.as_bytes())
}

/// `items` with a prompt-cache breakpoint on the last content block of each item in `points`.
pub fn mark_cache_points(items: &[Value], points: &[usize]) -> Vec<Value> {
    let mut out = items.to_vec();
    mark_cache_points_in_place(&mut out, points);
    out
}

pub fn mark_cache_points_in_place(items: &mut [Value], points: &[usize]) {
    for &i in points {
        if let Some(item) = items.get_mut(i) {
            mark(item);
        }
    }
}

fn mark_cloned(item: &Value) -> Value {
    let mut out = item.clone();
    mark(&mut out);
    out
}

fn mark(item: &mut Value) {
    if let Some(Value::Array(content)) = item.get_mut("content") {
        if let Some(Value::Object(last)) = content.last_mut() {
            last.insert("cache_control".into(), json!({"type": "ephemeral"}));
        }
    }
}

fn marked(record: &Value, i: usize) -> bool {
    record
        .get("cache_points")
        .and_then(Value::as_array)
        .is_some_and(|points| points.iter().any(|p| p.as_u64() == Some(i as u64)))
}

fn ts() -> Value {
    util::float(round(util::now(), 3))
}

pub struct Trace {
    dir: PathBuf,
    blobs: PathBuf,
    requests: PathBuf,
    seen: HashSet<String>,
    n: i64,
    last: Vec<String>,
}

fn lines(path: &Path) -> Vec<Value> {
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return vec![],
    };
    std::io::BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| rattlehand_json::from_str(&l).ok()) // a line cut by a crash mid-write is skipped
        .collect()
}

fn hashes(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

impl Trace {
    pub fn new(dir: &Path) -> Trace {
        let _ = std::fs::create_dir_all(dir);
        let blobs = dir.join("blobs.jsonl");
        let requests = dir.join("requests.jsonl");
        let mut seen = HashSet::new();
        if let Ok(f) = std::fs::File::open(&blobs) {
            let mut reader = std::io::BufReader::with_capacity(64 * 1024, f);
            let mut buf = Vec::with_capacity(4096);
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
                        let line = line.strip_suffix(b"\r").unwrap_or(line);
                        // Format: {"h":"<64 hex>","v":...}
                        if line.len() >= 78
                            && line.starts_with(b"{\"h\":\"")
                            && &line[70..76] == b"\",\"v\":"
                            && line.ends_with(b"}")
                            && line[6..70].iter().all(|b| b.is_ascii_hexdigit())
                        {
                            if let Ok(hash) = std::str::from_utf8(&line[6..70]) {
                                seen.insert(hash.to_owned());
                            }
                        }
                    }
                }
            }
        }
        let (mut n, mut last) = (0, Vec::new());
        if let Ok(f) = std::fs::File::open(&requests) {
            let mut reader = std::io::BufReader::with_capacity(64 * 1024, f);
            let mut line = String::with_capacity(4096);
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if !line.contains("\"kind\":\"request\"") && !line.contains("\"kind\": \"request\"") {
                            continue;
                        }
                        if let Ok(rec) = rattlehand_json::from_str(&line) {
                            if rec.get("kind").and_then(Value::as_str) == Some("request") {
                                n = rec.get("n").and_then(Value::as_i64).unwrap_or(n);
                                let keep = rec.get("keep").and_then(Value::as_u64).unwrap_or(0) as usize;
                                last.truncate(keep);
                                last.extend(hashes(rec.get("add")));
                            }
                        }
                    }
                }
            }
        }
        Trace { dir: dir.to_path_buf(), blobs, requests, seen, n, last }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn put_buffered(&mut self, value: &Value, pending: &mut String) -> String {
        let (h, _) = pyjson::hash_value(value, COMPACT);
        if !self.seen.contains(&h) {
            pending.push_str("{\"h\":\"");
            pending.push_str(&h);
            pending.push_str("\",\"v\":");
            pyjson::push_to(pending, value, COMPACT);
            pending.push_str("}\n");
            self.seen.insert(h.clone());
        }
        h
    }

    fn flush_blobs(&self, pending: &str) {
        if !pending.is_empty() {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.blobs) {
                let _ = f.write_all(pending.as_bytes());
            }
        }
    }

    pub fn put(&mut self, value: &Value) -> String {
        let mut pending = String::new();
        let h = self.put_buffered(value, &mut pending);
        self.flush_blobs(&pending);
        h
    }

    /// Record a request about to be sent (its items unmarked, `cache_points` beside them); returns its number.
    pub fn request(&mut self, body: &Map, key: &str, turn: i64, cache_points: &[usize]) -> i64 {
        let items = body.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let mut pending = String::new();
        let hs: Vec<String> = items.iter().map(|it| self.put_buffered(it, &mut pending)).collect();
        let mut keep = 0;
        while keep < hs.len().min(self.last.len()) && hs[keep] == self.last[keep] {
            keep += 1;
        }
        let (req_sha, req_bytes) = if cache_points.is_empty() {
            pyjson::hash_object(body, pyjson::DEFAULT)
        } else {
            pyjson::hash_object_with_marked(body, key, items, cache_points, mark_cloned, pyjson::DEFAULT)
        };
        let (frame_h, _) = pyjson::hash_object_with_hole(body, key, HOLE, COMPACT);
        if !self.seen.contains(&frame_h) {
            pending.push_str("{\"h\":\"");
            pending.push_str(&frame_h);
            pending.push_str("\",\"v\":");
            pyjson::push_object_with_hole(&mut pending, body, key, HOLE, COMPACT);
            pending.push_str("}\n");
            self.seen.insert(frame_h.clone());
        }
        self.flush_blobs(&pending);
        self.n += 1;
        let mut rec = Map::new();
        rec.insert("n".into(), json!(self.n));
        rec.insert("kind".into(), json!("request"));
        rec.insert("ts".into(), ts());
        rec.insert("turn".into(), json!(turn));
        rec.insert("frame".into(), json!(frame_h));
        rec.insert("key".into(), json!(key));
        rec.insert("keep".into(), json!(keep));
        rec.insert("add".into(), json!(hs[keep..].to_vec()));
        rec.insert("items".into(), json!(hs.len()));
        rec.insert("sha".into(), json!(req_sha));
        rec.insert("bytes".into(), json!(req_bytes));
        if !cache_points.is_empty() {
            rec.insert("cache_points".into(), json!(cache_points));
        }
        self.write(Value::Object(rec));
        self.last = hs;
        self.n
    }

    pub fn response(&mut self, n: i64, ok: bool, mut fields: Map) {
        // Replaced where it is, since the order of the fields is part of the record.
        if let Some(Value::Array(out)) = fields.get("output").cloned() {
            let mut pending = String::new();
            let hs: Vec<Value> = out.iter().map(|it| Value::String(self.put_buffered(it, &mut pending))).collect();
            self.flush_blobs(&pending);
            fields.insert("output".into(), Value::Array(hs));
        }
        let mut rec = Map::new();
        rec.insert("n".into(), json!(n));
        rec.insert("kind".into(), json!("response"));
        rec.insert("ts".into(), ts());
        rec.insert("ok".into(), json!(ok));
        rec.extend(fields);
        self.write(Value::Object(rec));
    }

    /// Something else about request n, e.g. a streamed reasoning summary ("summary", text=...).
    pub fn note(&mut self, n: Option<i64>, kind: &str, fields: Map) {
        let mut rec = Map::new();
        rec.insert("n".into(), n.map(Value::from).unwrap_or(Value::Null));
        rec.insert("kind".into(), json!(kind));
        rec.insert("ts".into(), ts());
        rec.extend(fields);
        self.write(Value::Object(rec));
    }

    /// A context edit: the items before it (without this turn's tail) and after it.
    pub fn edit(&mut self, turn: i64, when: &str, old: &[Value], new: &[Value]) {
        let mut pending = String::new();
        let before: Vec<String> = old.iter().map(|it| self.put_buffered(it, &mut pending)).collect();
        let after: Vec<String> = new.iter().map(|it| self.put_buffered(it, &mut pending)).collect();
        self.flush_blobs(&pending);
        let (ib, ia): (HashSet<&String>, HashSet<&String>) = (before.iter().collect(), after.iter().collect());
        let removed: Vec<&String> = before.iter().filter(|h| !ia.contains(h)).collect();
        let added: Vec<&String> = after.iter().filter(|h| !ib.contains(h)).collect();
        let rec = json!({"kind": "edit", "ts": ts(), "turn": turn, "when": when, "removed": removed,
                         "added": added, "after": after});
        self.write(rec);
    }

    fn write(&self, rec: Value) {
        let _ = util::append_line(&self.requests, &pyjson::to_string(&rec, COMPACT));
    }
}

/// Rebuilds what a run's model calls sent and received, and what its context edits did, from its trace dir.
pub struct Reader {
    pub blobs: HashMap<String, Value>,
    pub requests: BTreeMap<i64, Value>,
    pub responses: BTreeMap<i64, Vec<Value>>,
    pub edits: Vec<Value>,
    pub notes: Vec<Value>,
}

impl Reader {
    pub fn new(dir: &Path) -> Reader {
        Self::from_records(lines(&dir.join("blobs.jsonl")), lines(&dir.join("requests.jsonl")))
    }

    pub(super) fn from_records(values: Vec<Value>, records: Vec<Value>) -> Reader {
        let mut blobs = HashMap::new();
        for mut rec in values {
            if let (Some(h), Some(v)) = (rec.get("h").and_then(Value::as_str).map(str::to_owned), rec.get_mut("v")) {
                blobs.insert(h, v.take());
            }
        }
        let (mut requests, mut responses, mut edits, mut notes) = (BTreeMap::new(), BTreeMap::new(), vec![], vec![]);
        let mut last: Vec<String> = vec![];
        for mut rec in records {
            match rec.get("kind").and_then(Value::as_str) {
                Some("request") => {
                    let keep = rec.get("keep").and_then(Value::as_u64).unwrap_or(0) as usize;
                    last.truncate(keep);
                    last.extend(hashes(rec.get("add")));
                    rec["list"] = json!(last);
                    let n = rec.get("n").and_then(Value::as_i64).unwrap_or(0);
                    requests.insert(n, rec);
                }
                Some("edit") => edits.push(rec),
                Some("response") => {
                    let n = rec.get("n").and_then(Value::as_i64).unwrap_or(0);
                    responses.entry(n).or_insert_with(Vec::new).push(rec);
                }
                _ => notes.push(rec),
            }
        }
        Reader { blobs, requests, responses, edits, notes }
    }

    /// Request n exactly as it was sent.
    pub fn body(&self, n: i64) -> Option<Value> {
        let rec = self.requests.get(&n)?;
        let mut frame = self.blobs.get(rec.get("frame")?.as_str()?)?.as_object()?.clone();
        let mut items = Vec::new();
        for (i, hash) in rec.get("list")?.as_array()?.iter().enumerate() {
            let mut item = self.blobs.get(hash.as_str()?)?.clone();
            if marked(rec, i) {
                mark(&mut item);
            }
            items.push(item);
        }
        frame.insert(rec.get("key")?.as_str()?.to_string(), Value::Array(items));
        Some(Value::Object(frame))
    }

    pub fn check(&self, n: i64) -> bool {
        match (self.body(n), self.requests.get(&n).and_then(|r| r.get("sha")).and_then(Value::as_str)) {
            (Some(b), Some(want)) => sha(&pyjson::dumps(&b)) == want,
            _ => false,
        }
    }

    /// Reuse the digest of the unchanged start of the previous request. This also works for a
    /// retry, an edit in the middle, and Anthropic cache markers that move from call to call.
    pub fn mismatches(&self) -> Vec<i64> {
        let mut verifier = Verifier::default();
        self.requests
            .iter()
            .filter(|(_, record)| verifier.check(&self.blobs, record) != Some(true))
            .map(|(&n, _)| n)
            .collect()
    }

    pub fn output(&self, n: i64) -> Option<Vec<Value>> {
        for rec in self.responses.get(&n)? {
            if rec.get("ok") == Some(&json!(true)) {
                if let Some(out) = rec.get("output").and_then(Value::as_array) {
                    return Some(
                        out.iter().filter_map(|h| h.as_str().and_then(|h| self.blobs.get(h).cloned())).collect(),
                    );
                }
            }
        }
        None
    }
}

#[derive(Default)]
struct Verifier<'a> {
    frame: Option<(&'a str, &'a str)>,
    prefix: Sha256,
    suffix: String,
    // One hash state per item of the preceding request, including its cache marker if present.
    states: Vec<(&'a str, bool, Sha256)>,
}

impl<'a> Verifier<'a> {
    fn check(&mut self, blobs: &HashMap<String, Value>, rec: &'a Value) -> Option<bool> {
        let frame = rec.get("frame")?.as_str()?;
        let key = rec.get("key")?.as_str()?;
        if self.frame != Some((frame, key)) {
            let (prefix, suffix) = pyjson::array_frame(blobs.get(frame)?.as_object()?, key)?;
            self.prefix = Sha256::new_with_prefix(prefix);
            self.suffix = suffix;
            self.frame = Some((frame, key));
            self.states.clear();
        }
        let list = rec.get("list")?.as_array()?;
        self.states.truncate(list.len());
        for (i, hash) in list.iter().enumerate() {
            let id = hash.as_str()?;
            let cached = marked(rec, i);
            if self.states.get(i).is_some_and(|&(h, c, _)| h == id && c == cached) {
                continue;
            }
            self.states.truncate(i);
            let mut digest = self.last();
            if i > 0 {
                digest.update(", ");
            }
            let item = blobs.get(id)?;
            if cached {
                let mut copy = item.clone();
                mark(&mut copy);
                digest.update(pyjson::dumps(&copy));
            } else {
                digest.update(pyjson::dumps(item));
            }
            self.states.push((id, cached, digest));
        }
        let mut digest = self.last();
        digest.update(&self.suffix);
        Some(util::digest_hex(&digest.finalize()) == rec.get("sha")?.as_str()?)
    }

    fn last(&self) -> Sha256 {
        self.states.last().map_or(&self.prefix, |(_, _, digest)| digest).clone()
    }
}
