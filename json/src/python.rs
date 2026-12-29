//! Where the proved reader and writer meet Python: how it writes numbers and what it says about a text that isn't
//! JSON. Nothing here is proved; `tests/json_parity.py` compares it with Python.

use crate::read::{self, Fault, Mode, What};
use crate::write::{put_quoted, write, Layout};
use crate::{Map, Number, Value};
use std::fmt;

/// The most digits that Python turns into a whole number.
const DIGITS: usize = 4300;

/// What Python says when `json.loads` fails.
#[derive(Clone, PartialEq)]
pub struct Error {
    text: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn error(fault: &Fault, text: &str) -> Error {
    let what = match fault.what {
        What::NoValue => "Expecting value",
        What::NoName => "Expecting property name enclosed in double quotes",
        What::NoColon => "Expecting ':' delimiter",
        What::NoComma => "Expecting ',' delimiter",
        What::Extra => "Extra data",
        What::OpenText => "Unterminated string starting at",
        What::Control => "Invalid control character at",
        What::BadEscape => "Invalid \\escape",
        What::BadUnicode => "Invalid \\uXXXX escape",
        What::Encoding => "Invalid text",
        What::TooDeep => return Error { text: "maximum recursion depth exceeded while decoding a JSON text".to_string() },
    };
    placed(what, text, fault.at)
}

/// The place in lines, columns and characters, as `JSONDecodeError` counts them.
fn placed(what: &str, text: &str, at: usize) -> Error {
    let before = &text[..at];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = before[before.rfind('\n').map_or(0, |newline| newline + 1)..].chars().count() + 1;
    Error { text: format!("{what}: line {line} column {column} (char {})", before.chars().count()) }
}

/// Turns each number into what Python makes of it.
fn settle(value: &mut Value) -> Result<()> {
    match value {
        Value::Number(number) => settle_number(number)?,
        Value::Array(items) => {
            for item in items {
                settle(item)?;
            }
        }
        Value::Object(map) => {
            for (_, field) in map.fields.iter_mut() {
                settle(field)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn settle_number(number: &mut Number) -> Result<()> {
    if number.is_f64() {
        if let Some(float) = number.as_f64() {
            number.text = float_repr(float);
        }
        return Ok(());
    }
    let digits = number.text.trim_start_matches('-').len();
    if digits > DIGITS {
        return Err(Error {
            text: format!(
                "Exceeds the limit ({DIGITS} digits) for integer string conversion: value has {digits} digits; use \
                 sys.set_int_max_str_digits() to increase the limit"
            ),
        });
    }
    if number.text == "-0" {
        number.text = "0".to_string();
    }
    Ok(())
}

/// `json.loads(text)`, except that half a surrogate pair becomes U+FFFD, since a `String` can't hold it.
pub fn from_str(text: &str) -> Result<Value> {
    if text.starts_with('\u{feff}') {
        return Err(placed("Unexpected UTF-8 BOM (decode using utf-8-sig)", text, 0));
    }
    let mut value = read::read(text.as_bytes()).map_err(|fault| error(&fault, text))?;
    settle(&mut value)?;
    Ok(value)
}

pub fn from_slice(bytes: &[u8]) -> Result<Value> {
    match std::str::from_utf8(bytes) {
        Ok(text) => from_str(text),
        Err(error) => Err(Error { text: not_utf8(bytes, error.valid_up_to(), error.error_len()) }),
    }
}

/// The text of Python's `UnicodeDecodeError` for the `length` bytes at `start`, or all from there when they are cut off.
fn not_utf8(bytes: &[u8], start: usize, length: Option<usize>) -> String {
    let first = bytes[start];
    let why = match length {
        None => "unexpected end of data",
        Some(_) if (0xc2..=0xf4).contains(&first) => "invalid continuation byte",
        Some(_) => "invalid start byte",
    };
    match length.unwrap_or(bytes.len() - start) {
        1 => format!("'utf-8' codec can't decode byte 0x{first:02x} in position {start}: {why}"),
        more => format!("'utf-8' codec can't decode bytes in position {start}-{}: {why}", start + more - 1),
    }
}

/// The object or list that `text` begins with, as Python's `raw_decode` finds it, and how long its text is.
pub fn prefix(text: &str) -> Option<(Value, usize)> {
    let mut state = read::start();
    for (at, byte) in text.bytes().enumerate() {
        state = read::step(state, at, byte);
        match state.mode {
            Mode::Done(mut value) => return settle(&mut value).ok().map(|_| (value, at + 1)),
            Mode::Broken(_) => return None,
            _ => {}
        }
    }
    None
}

/// How `json.dumps` was called: its layout, and whether it wrote text that isn't ASCII as `\uXXXX`.
#[derive(Clone, Copy)]
pub struct Style {
    pub layout: Layout,
    pub ensure_ascii: bool,
}

pub fn dumps(value: &Value, style: Style) -> String {
    let mut out = Vec::new();
    write(value, style.layout, 0, &mut out);
    finished(out, style.ensure_ascii)
}

/// `dumps` of a text.
pub fn quoted(text: &str, ensure_ascii: bool) -> String {
    let mut out = Vec::new();
    put_quoted(&mut out, text.as_bytes());
    finished(out, ensure_ascii)
}

fn finished(out: Vec<u8>, ensure_ascii: bool) -> String {
    let text = String::from_utf8(out).expect("the writer adds only ASCII to the texts");
    // Outside of the texts everything is ASCII, so this changes only them.
    if ensure_ascii { ascii(text) } else { text }
}

fn ascii(text: String) -> String {
    if text.bytes().all(|byte| byte < 0x7f) {
        return text;
    }
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if c < '\u{7f}' {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}

/// As `serde_json` writes it, with no space.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&dumps(self, Style { layout: Layout::Compact, ensure_ascii: false }))
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl fmt::Display for Map {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", Value::Object(self.clone()))
    }
}

/// The shortest digits that read back as `float`, as `1.5e-7`. When two are equally near, the even one is taken, as in
/// Python. Rattle's `{:e}` may take the other one, as Rust's may.
fn shortest(float: f64) -> String {
    let text = format!("{float:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap();
    // The exact value, further than any tie goes on: a tie is these digits, a 5 and zeros.
    let exact = format!("{float:.40e}");
    if exact.len() > mantissa.len() && mantissa.contains('.') {
        let (below, rest) = exact.split_once('e').unwrap().0.split_at(mantissa.len());
        let even = below.ends_with(['0', '2', '4', '6', '8']);
        if even && rest.starts_with('5') && rest[1..].bytes().all(|digit| digit == b'0') {
            let other = format!("{below}e{exponent}");
            if other.parse() == Ok(float) {
                return other;
            }
        }
    }
    text
}

/// `repr(float)`: the shortest digits that read back as the same float, in fixed notation from 1e-4 up to 1e16 and in
/// exponent notation (`1e-05`, `1.5e+16`) outside it.
pub fn float_repr(float: f64) -> String {
    if float.is_nan() {
        return "NaN".to_string();
    }
    if float.is_infinite() {
        return if float > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let text = shortest(float);
    let (mantissa, exponent) = text.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    if !(-4..16).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs());
    }
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if exponent < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-exponent - 1) as usize));
    }
    let whole = exponent as usize + 1;
    if digits.len() <= whole {
        format!("{sign}{digits}{}.0", "0".repeat(whole - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..whole], &digits[whole..])
    }
}
