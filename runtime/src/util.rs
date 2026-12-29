//! Small helpers shared by the runtime and the interface: hashes, atomic JSON files, advisory locks, time.

use crate::pyjson;
use rattlehand_json::{Map, Value};
use crate::sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, IoSlice, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Obj = Map;

const HEX: &[u8; 16] = b"0123456789abcdef";

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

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

/// `round(x, n)` as Python does it: the exact value to `n` places, and an exact half to the even digit.
pub fn round(x: f64, n: i32) -> f64 {
    format!("{x:.*}", n as usize).parse().unwrap_or(x)
}

/// Python's `f"{x:g}"` for the small waits that appear in logs.
pub fn fmt_g(x: f64) -> String {
    let s = format!("{x:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".into() } else { s.to_string() }
}

/// What Python calls an error's `strerror`.
pub fn strerror(error: &io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error").next().unwrap_or("").to_string()
}

/// A JSON number that Python would write as a float (`3.0`), not an int.
pub fn float(x: f64) -> Value {
    rattlehand_json::Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
}

pub fn read_json(path: &Path) -> io::Result<Value> {
    let bytes = fs::read(path)?;
    rattlehand_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// `read_json(path, default)`: the default only when the file is missing.
pub fn read_json_or(path: &Path, default: Value) -> io::Result<Value> {
    match read_json(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(default),
        other => other,
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{}.{seq:x}.tmp", std::process::id()))
}

/// Write through a temporary file and rename, so a crash leaves the old file whole. Returns the bytes written.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = tmp_path(path);
    let mut f = match File::create(&tmp) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            File::create(&tmp)?
        }
        Err(e) => return Err(e),
    };
    f.write_all(data)?;
    drop(f);
    fs::rename(&tmp, path)
}

/// `write_json` of the runtime: indent 1, non-ASCII kept, a trailing newline.
pub fn write_json(path: &Path, data: &Value) -> io::Result<Vec<u8>> {
    let raw = pyjson::to_string_with_newline(data, pyjson::FILE).into_bytes();
    write_atomic(path, &raw)?;
    Ok(raw)
}

/// Python's `json.dumps(data, indent=1) + "\n"` (ASCII escapes), as session.json and auth.json are written.
pub fn write_json_ascii(path: &Path, data: &Value) -> io::Result<()> {
    write_atomic(path, pyjson::to_string_with_newline(data, pyjson::FILE_ASCII).as_bytes())
}

pub fn append_line(path: &Path, line: &str) -> io::Result<()> {
    let mut f = match OpenOptions::new().create(true).append(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            OpenOptions::new().create(true).append(true).open(path)?
        }
        Err(e) => return Err(e),
    };
    write_line(&mut f, line)
}

/// Write `line` + `\n` in a single syscall on the common path.
pub(crate) fn write_line(w: &mut impl Write, line: &str) -> io::Result<()> {
    let bytes = line.as_bytes();
    let total = bytes.len() + 1;
    let bufs = [IoSlice::new(bytes), IoSlice::new(b"\n")];
    let n = w.write_vectored(&bufs)?;
    if n == total {
        return Ok(());
    }
    if n < bytes.len() {
        w.write_all(&bytes[n..])?;
    }
    w.write_all(b"\n")
}

/// An advisory `flock` held until dropped.
pub struct FileLock {
    file: File,
}

impl FileLock {
    fn open(path: &Path) -> io::Result<File> {
        match OpenOptions::new().create(true).append(true).read(true).open(path) {
            Ok(f) => Ok(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                OpenOptions::new().create(true).append(true).read(true).open(path)
            }
            Err(e) => Err(e),
        }
    }

    /// Shared probes from two readers must not mistake each other for an active writer.
    pub(crate) fn held(path: &Path) -> bool {
        let Ok(file) = File::open(path) else { return false };
        file.try_lock_shared().is_err()
    }

    /// Lock an existing directory for short metadata updates. A late background result must never
    /// recreate a session that the person has moved to Trash.
    pub(crate) fn directory(path: &Path) -> io::Result<FileLock> {
        let file = File::open(path)?;
        file.lock()?;
        Ok(FileLock { file })
    }

    /// Wait for the lock.
    pub fn exclusive(path: &Path) -> io::Result<FileLock> {
        let file = Self::open(path)?;
        file.lock()?;
        Ok(FileLock { file })
    }

    /// The lock within half a second, or None when another process holds it.
    pub fn exclusive_soon(path: &Path) -> io::Result<Option<FileLock>> {
        for _ in 0..20 {
            if let Some(lock) = Self::try_exclusive(path)? {
                return Ok(Some(lock));
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        Self::try_exclusive(path)
    }

    /// The lock now, or None when another process holds it.
    pub fn try_exclusive(path: &Path) -> io::Result<Option<FileLock>> {
        let file = Self::open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(FileLock { file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Year, month, day, and the second of the day in UTC.
fn civil(seconds: i64) -> (i64, i64, i64, i64) {
    // Days since 0000-03-01, in eras of 400 years. From here a leap day is the last day of its year.
    let days = seconds.div_euclid(86400) + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (year + era * 400 + i64::from(month <= 2), month, date, seconds.rem_euclid(86400))
}

/// The seconds since 1970 at the start of a day in UTC.
fn day_start(year: i64, month: i64, date: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let (era, year) = (year.div_euclid(400), year.rem_euclid(400));
    let day = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + date - 1;
    (era * 146_097 + year * 365 + year / 4 - year / 100 + day - 719_468) * 86400
}

/// `HH:MM:SS`, for harness.log. In UTC: Python takes the local time zone, which in a container is UTC too.
pub fn clock() -> String {
    let (_, _, _, second) = civil(now() as i64);
    format!("{:02}:{:02}:{:02}", second / 3600, second / 60 % 60, second % 60)
}

/// The seconds since 1970 of a date in a header, as `Wed, 21 Oct 2015 07:28:00 GMT`.
pub fn http_date(text: &str) -> Option<i64> {
    let text = text.split_once(',').map_or(text, |(_, date)| date);
    let words: Vec<&str> = text.split_whitespace().collect();
    let [date, month, year, time, zone] = words.as_slice() else { return None };
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let month = months.iter().position(|name| month.to_lowercase() == *name)? as i64 + 1;
    let time: Vec<i64> = time.split(':').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    let [hour, minute, second] = time.as_slice() else { return None };
    let ahead = match zone.parse::<i64>() {
        Ok(offset) => (offset / 100 * 60 + offset % 100) * 60,
        Err(_) if ["GMT", "UTC", "UT", "Z"].contains(zone) => 0,
        Err(_) => return None,
    };
    let day = day_start(year.parse().ok()?, month, date.parse().ok()?);
    Some(day + hour * 3600 + minute * 60 + second - ahead)
}

/// The text of `$HOME`, or "/" when unset.
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// Look up a program on PATH, like `shutil.which`.
pub fn which(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(name);
        if let Ok(meta) = fs::metadata(&p) {
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return Some(p);
            }
        }
    }
    None
}

/// Python's `str.strip()`, which also takes U+001C to U+001F for white space.
pub fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// The text as Python reads a text file: each `\r\n` or `\r` becomes `\n`.
pub fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Python's `repr` of a path.
pub fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn random() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    let got = std::os::linux::getrandom(&mut bytes, 0);
    assert!(got == 16, "getrandom gave {got}");
    bytes
}

/// A random UUID (version 4) as 32 hexadecimal digits.
pub fn uuid() -> String {
    let mut bytes = random();
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    digest_hex(&bytes)
}

/// A random number from 0 to 1.
pub fn random_unit() -> f64 {
    let bytes = random();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64 / u32::MAX as f64
}

/// The name of the account that runs this program, as Python's `getpass.getuser()` finds it.
pub fn user() -> String {
    for name in ["LOGNAME", "USER", "LNAME", "USERNAME"] {
        if let Some(user) = std::env::var(name).ok().filter(|user| !user.is_empty()) {
            return user;
        }
    }
    let id = std::os::linux::getuid().to_string();
    let accounts = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let own = accounts.lines().find(|line| line.split(':').nth(2) == Some(id.as_str()));
    own.and_then(|line| line.split(':').next()).unwrap_or("the current user").to_string()
}

/// Truncate a string to at most `n` characters (not bytes).
pub fn clip(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_owned();
    }
    match s.char_indices().nth(n) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}

/// Shorthand for building a JSON object from pairs in order.
#[macro_export]
macro_rules! obj {
    ($($k:expr => $v:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = rattlehand_json::Map::new();
        $( m.insert(($k).to_string(), rattlehand_json::Value::from($v)); )*
        rattlehand_json::Value::Object(m)
    }};
}

/// `d.get(k)` as a string slice, "" when absent or not a string.
pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Python truthiness of a JSON value.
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

/// Python's `str.splitlines()`: besides `\n` and `\r\n`, a lone `\r`, `\x0b`, `\x0c`, `\x1c` to `\x1e`, U+0085,
/// U+2028 and U+2029 end a line too. Use it where the Python code calls `splitlines()`, so that both programs see
/// the same lines.
pub fn splitlines(text: &str) -> SplitLines<'_> {
    SplitLines(text)
}

/// The iterator of `splitlines`.
pub struct SplitLines<'a>(&'a str);

impl<'a> Iterator for SplitLines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.0.is_empty() {
            return None;
        }
        let b = self.0.as_bytes();
        let mut i = 0usize;
        while i < b.len() {
            match b[i] {
                b'\n' | 0x0b | 0x0c | 0x1c..=0x1e => {
                    let line = &self.0[..i];
                    self.0 = &self.0[i + 1..];
                    return Some(line);
                }
                b'\r' => {
                    let line = &self.0[..i];
                    let skip = if i + 1 < b.len() && b[i + 1] == b'\n' { 2 } else { 1 };
                    self.0 = &self.0[i + skip..];
                    return Some(line);
                }
                0xc2 if i + 1 < b.len() && b[i + 1] == 0x85 => {
                    let line = &self.0[..i];
                    self.0 = &self.0[i + 2..];
                    return Some(line);
                }
                0xe2 if i + 2 < b.len() && b[i + 1] == 0x80 && (b[i + 2] == 0xa8 || b[i + 2] == 0xa9) => {
                    let line = &self.0[..i];
                    self.0 = &self.0[i + 3..];
                    return Some(line);
                }
                _ => i += 1,
            }
        }
        Some(std::mem::take(&mut self.0))
    }
}

/// The separator used for token and character counts in Freehand's interface.
pub fn commas(mut n: u64) -> String {
    let mut buf = [0u8; 27];
    let mut i = buf.len();
    let mut digits = 0u8;
    loop {
        if digits > 0 && digits.is_multiple_of(3) {
            i -= 1;
            buf[i] = b',';
        }
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        digits += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).unwrap().to_owned()
}
