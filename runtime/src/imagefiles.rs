//! Images of the transcript: each is copied once into the session's folder, and the transcript keeps a reference to the
//! copy, which is replaced by the data only in a request. This follows Freehand's `imagefiles.py`.

use crate::util::{home_dir, sha_hex, strerror};
use crate::{base64, providers};
use rattlehand_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

pub const PREFIX: &str = "freehand-image:";
const DIRECTORY: &str = "image-blobs";
const MAX_BYTES: usize = 20_000_000;

/// Why an image can't be sent.
#[derive(Debug)]
pub enum Refused {
    Because(String),
    Os(io::Error, PathBuf),
}

fn because<T>(why: &str) -> Result<T, Refused> {
    Err(Refused::Because(why.to_string()))
}

impl Refused {
    /// Without the path, for what a transcript keeps.
    fn short(&self) -> String {
        match self {
            Refused::Because(why) => why.clone(),
            Refused::Os(error, _) => strerror(error),
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Because(why) => f.write_str(why),
            Refused::Os(error, path) => match error.raw_os_error() {
                Some(number) => write!(f, "[Errno {number}] {}: '{}'", strerror(error), path.display()),
                None => write!(f, "{error}"),
            },
        }
    }
}

/// The format by its signature, or "". The extension is not evidence, and the API would refuse the whole request.
pub fn image_mime(data: &[u8]) -> &'static str {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif"
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else {
        ""
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        *entry = (0..8).fold(i as u32, |crc, _| if crc & 1 == 1 { crc >> 1 ^ 0xedb8_8320 } else { crc >> 1 });
    }
    !data.iter().fold(!0, |crc, byte| table[((crc ^ u32::from(*byte)) & 0xff) as usize] ^ crc >> 8)
}

fn number(data: &[u8]) -> usize {
    data.iter().fold(0, |sum, byte| sum << 8 | usize::from(*byte))
}

/// Checks where the chunks end and their sums, but doesn't unpack the pixels, which nobody vouches for.
fn complete_png(data: &[u8]) -> bool {
    if !data[8..].starts_with(b"\0\0\0\x0dIHDR") {
        return false;
    }
    let mut at = 8;
    let mut has_pixels = false;
    while at + 12 <= data.len() {
        let size = number(&data[at..at + 4]);
        let kind = &data[at + 4..at + 8];
        let end = at + 8 + size;
        if end + 4 > data.len() || crc32(&data[at + 4..end]) as usize != number(&data[end..end + 4]) {
            return false;
        }
        has_pixels |= kind == b"IDAT" && size > 0;
        if kind == b"IEND" {
            return has_pixels && size == 0;
        }
        at = end + 4;
    }
    false
}

/// Where `part` starts in `data`, from `from` on.
fn find(data: &[u8], part: &[u8], from: usize) -> Option<usize> {
    let rest = data.get(from..)?;
    rest.windows(part.len()).position(|window| window == part).map(|at| from + at)
}

/// A screenshot can have its signature while it is still being written. This looks at the frame, not at the pixels.
fn looks_complete(data: &[u8]) -> bool {
    match image_mime(data) {
        "image/png" => complete_png(data),
        "image/jpeg" => find(data, b"\xff\xda", 0).is_some_and(|scan| find(data, b"\xff\xd9", scan + 8).is_some()),
        "image/gif" => find(data, b"\x2c", 13).is_some_and(|frame| find(data, b"\0;", frame + 11).is_some()),
        "image/webp" => {
            let end = 8 + u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
            20 < end
                && end <= data.len()
                && [b"VP8 ".as_slice(), b"VP8L".as_slice(), b"VP8X".as_slice()].contains(&&data[12..16])
        }
        _ => false,
    }
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>, Refused> {
    // A pipe or a device could block a model call for good.
    if !path.is_file() {
        return because("image does not exist or is not a regular file.");
    }
    let mut data = vec![];
    fs::File::open(path)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut data))
        .map_err(|error| Refused::Os(error, path.to_path_buf()))?;
    if data.len() > limit {
        return because("image is too large.");
    }
    if !looks_complete(&data) {
        return because("not a supported PNG, JPEG, GIF or WEBP image.");
    }
    Ok(data)
}

fn unquote(text: &str) -> Option<String> {
    let mut out = vec![];
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let hex = after.get(..2).filter(|two| byte == b'%' && two.iter().all(u8::is_ascii_hexdigit));
        rest = match hex {
            Some(two) => {
                out.push(u8::from_str_radix(std::str::from_utf8(two).ok()?, 16).ok()?);
                &after[2..]
            }
            None => {
                out.push(byte);
                after
            }
        };
    }
    String::from_utf8(out).ok()
}

fn is_file_url(raw: &str) -> bool {
    raw.get(..5).is_some_and(|start| start.eq_ignore_ascii_case("file:"))
}

fn local_path(raw: &str) -> Result<String, Refused> {
    let mut raw = raw.to_string();
    if is_file_url(&raw) {
        let place = raw[5..].split(['?', '#']).next().unwrap_or("");
        let (host, path) = match place.strip_prefix("//") {
            Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
            None => ("", place),
        };
        if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) || !path.starts_with('/') {
            return because("not a local file URL.");
        }
        raw = match unquote(path) {
            Some(path) => path,
            None => return because("a file URL has text that is not UTF-8."),
        };
    }
    if raw.contains('\0') {
        return because("local image path contains a NUL byte.");
    }
    Ok(raw)
}

/// The path without links, `.` and `..`, as far as it exists.
fn resolve(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                out.push(name);
                out = fs::canonicalize(&out).unwrap_or(out);
            }
            _ => {}
        }
    }
    out
}

fn is_link(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_symlink())
}

/// The image that the model or the person named. `home` is the session's folder.
pub fn local_data(raw: &str, workdir: &Path, home: Option<&Path>, limit: usize) -> Result<Vec<u8>, Refused> {
    let raw = local_path(raw)?;
    let raw = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => home_dir().join(rest.trim_start_matches('/')),
        _ => PathBuf::from(raw),
    };
    let path = resolve(&workdir.join(raw));
    let mut roots = vec![workdir.to_path_buf(), std::env::temp_dir(), PathBuf::from("/tmp")];
    if let Some(images) = home.map(|home| home.join("images")).filter(|images| !is_link(images)) {
        roots.push(images);
    }
    if !roots.iter().map(|root| resolve(root)).any(|root| path != root && path.starts_with(&root)) {
        return because("image is outside the working, attachment and temporary directories.");
    }
    read(&path, limit)
}

/// Keeps a copy of the image and gives the reference to it.
fn store(home: &Path, data: &[u8]) -> Result<String, Refused> {
    let folder = home.join(DIRECTORY);
    let digest = sha_hex(data);
    let target = folder.join(&digest);
    let os = |error: io::Error| Refused::Os(error, target.clone());
    match fs::DirBuilder::new().mode(0o700).create(&folder) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(os(error)),
        _ => {}
    }
    if is_link(&folder) {
        return because("invalid image storage directory.");
    }
    if !target.exists() {
        // Another process may open the conversation during the write, so the copy gets its name when it is whole.
        let part = folder.join(format!("tmp{}", std::process::id()));
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&part)
            .and_then(|mut file| file.write_all(data))
            .and_then(|_| fs::rename(&part, &target));
        if let Err(error) = written {
            let _ = fs::remove_file(&part);
            return Err(os(error));
        }
    }
    Ok(format!("{PREFIX}{digest}"))
}

fn text<'a>(value: Option<&'a Value>) -> Option<&'a str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn kind(block: &Value) -> &str {
    block.get("type").and_then(Value::as_str).unwrap_or("")
}

/// The address of an image block, unless it has its data itself.
fn address(block: &Value) -> Option<&str> {
    match kind(block) {
        "image" => {
            let source = block.get("source");
            let own = |key: &str| text(source.and_then(|source| source.get(key)));
            match own("type") {
                Some("base64") if own("data").is_some() => None,
                Some("url") if own("url").is_some() => own("url"),
                _ => text(block.get("path")),
            }
        }
        "image_url" | "input_image" => {
            let mut raw = block.get("image_url");
            while let Some(Value::Object(fields)) = raw {
                raw = fields.get("url").filter(|url| crate::util::truthy(Some(url))).or(fields.get("image_url"));
            }
            text(raw).or(text(block.get("path")))
        }
        _ => None,
    }
}

type Convert<'a> = &'a mut dyn FnMut(&str) -> Result<Option<String>, Refused>;

fn part(block: &Value, provider: &str, inline: bool, convert: Convert) -> Value {
    if kind(block) == "tool_result" && block["content"].is_array() {
        return message(block, provider, inline, convert);
    }
    let mut url = address(block).map(str::to_string);
    if inline && kind(block) == "image" && block["source"]["type"] == "base64" {
        let own = |key: &str| block["source"][key].as_str().unwrap_or("None").to_string();
        url = Some(format!("data:{};base64,{}", own("media_type"), own("data")));
    }
    let Some(url) = url else { return block.clone() };
    let mut out = match convert(&url) {
        Ok(None) => return block.clone(),
        Err(why) => {
            let kind = if provider == providers::RESPONSES { "input_text" } else { "text" };
            json!({"type": kind, "text": format!("[harness] image not sent: {}", why.short())})
        }
        Ok(Some(value)) => {
            let inner = block["image_url"].as_object().and_then(|fields| fields.get("detail"));
            let detail = inner.or(block.get("detail")).and_then(Value::as_str);
            let detail = detail.filter(|detail| ["auto", "low", "high"].contains(detail));
            match provider {
                providers::ANTHROPIC => {
                    let source = match value[5..].split_once(";base64,") {
                        Some((mime, data)) if !value.starts_with(PREFIX) => {
                            json!({"type": "base64", "media_type": mime, "data": data})
                        }
                        _ => json!({"type": "url", "url": value}),
                    };
                    json!({"type": "image", "source": source})
                }
                providers::RESPONSES => {
                    let mut out = json!({"type": "input_image", "image_url": value});
                    if let Some(detail) = detail {
                        out["detail"] = json!(detail);
                    }
                    return out;
                }
                _ => {
                    let mut out = json!({"type": "image_url", "image_url": {"url": value}});
                    if let Some(detail) = detail {
                        out["image_url"]["detail"] = json!(detail);
                    }
                    out
                }
            }
        }
    };
    if let Some(cache) = block.get("cache_control") {
        out["cache_control"] = cache.clone();
    }
    out
}

fn message(item: &Value, provider: &str, inline: bool, convert: Convert) -> Value {
    let mut out = item.clone();
    if let Some(content) = out.get_mut("content").and_then(Value::as_array_mut) {
        for block in content.iter_mut() {
            *block = part(block, provider, inline, convert);
        }
    }
    out
}

/// Only what the person's messages have as images. A path in a text, in a reply or in a tool's arguments is no image.
fn replace(items: &[Value], provider: &str, inline: bool, convert: Convert) -> Vec<Value> {
    items
        .iter()
        .map(|item| match item["role"] == "user" && item["content"].is_array() {
            true => message(item, provider, inline, convert),
            false => item.clone(),
        })
        .collect()
}

fn has_scheme(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else { return false };
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

/// Copies the images that `items` name. For a message that is about to be sent (`pending`), inline ones too.
pub fn capture(items: &[Value], pending: bool, provider: &str, cfg: &Map, home: &Path) -> Vec<Value> {
    let workdir = text(cfg.get("workdir")).unwrap_or("/app");
    let cap = cfg.get("image_max_bytes").and_then(Value::as_i64).filter(|cap| *cap > 0);
    let limit = cap.map_or(MAX_BYTES, |cap| (cap as usize).min(MAX_BYTES));
    let mut freeze = |url: &str| {
        if let (true, Some((_, data))) = (pending && url.starts_with("data:image/"), url.split_once(";base64,")) {
            return match base64::decode(data) {
                Some(data) if data.len() <= MAX_BYTES && looks_complete(&data) => store(home, &data).map(Some),
                Some(_) => because("invalid or oversized image attachment."),
                None => because("Only base64 data is allowed"),
            };
        }
        if !is_file_url(url) && has_scheme(url) {
            return Ok(None);
        }
        store(home, &local_data(url, Path::new(workdir), Some(home), limit)?).map(Some)
    };
    replace(items, provider, pending, &mut freeze)
}

/// `items` with each reference replaced by the image's data.
pub fn outgoing(items: &[Value], provider: &str, home: &Path) -> Vec<Value> {
    let mut encoded: HashMap<String, String> = HashMap::new();
    let mut expand = |url: &str| {
        let Some(digest) = url.strip_prefix(PREFIX) else { return Ok(None) };
        if let Some(done) = encoded.get(url) {
            return Ok(Some(done.clone()));
        }
        let folder = home.join(DIRECTORY);
        let right = digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !right || is_link(&folder) || is_link(&folder.join(digest)) {
            return because("invalid image snapshot.");
        }
        let data = read(&folder.join(digest), MAX_BYTES)?;
        if sha_hex(&data) != digest {
            return because("image snapshot has changed.");
        }
        let value = format!("data:{};base64,{}", image_mime(&data), base64::encode(&data));
        encoded.insert(url.to_string(), value.clone());
        Ok(Some(value))
    };
    replace(items, provider, false, &mut expand)
}
