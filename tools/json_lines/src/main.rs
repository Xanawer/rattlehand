//! Lets a test drive the JSON crate. Each line of standard input is a text in hex. For a text that is JSON the answer
//! is `v` and the value as each style writes it (or `x`, if the value doesn't read back), and for another it is `e` and what is wrong; then comes the value that
//! the text begins with and its length, or `-`. All of it is in hex.

use rattlehand_json::read::read;
use rattlehand_json::write::write;
use rattlehand_json::{dumps, from_slice, prefix, Layout, Style, Value};
use std::io::{self, BufRead, Write};

fn digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        _ => byte - b'a' + 10,
    }
}

fn from_hex(text: &str) -> Vec<u8> {
    text.as_bytes().chunks(2).map(|pair| digit(pair[0]) * 16 + digit(pair[1])).collect()
}

fn put_hex(out: &mut String, text: &str) {
    for byte in text.bytes() {
        for part in [byte / 16, byte % 16] {
            out.push((if part < 10 { b'0' + part } else { b'a' + part - 10 }) as char);
        }
    }
}

const STYLES: [Style; 5] = [
    Style { layout: Layout::Spaced, ensure_ascii: true },
    Style { layout: Layout::Spaced, ensure_ascii: false },
    Style { layout: Layout::Compact, ensure_ascii: false },
    Style { layout: Layout::Lines, ensure_ascii: true },
    Style { layout: Layout::Lines, ensure_ascii: false },
];

/// `read` promises that a value reads back as itself if the value meets a condition. This finds one that doesn't.
fn reads_back(value: &Value) -> bool {
    [Layout::Spaced, Layout::Compact, Layout::Lines].into_iter().all(|layout| {
        let (mut text, mut again) = (Vec::new(), Vec::new());
        write(value, layout, 0, &mut text);
        match read(&text) {
            Ok(same) => write(&same, layout, 0, &mut again),
            Err(_) => return false,
        }
        text == again
    })
}

fn main() {
    let input = io::stdin();
    let mut output = io::stdout();
    for line in input.lock().lines() {
        let text = from_hex(&line.unwrap());
        let mut out = String::new();
        match from_slice(&text) {
            Ok(value) => {
                out.push(if reads_back(&value) { 'v' } else { 'x' });
                for style in STYLES {
                    out.push(' ');
                    put_hex(&mut out, &dumps(&value, style));
                }
            }
            Err(error) => {
                out.push_str("e ");
                put_hex(&mut out, &error.to_string());
            }
        }
        out.push(' ');
        match std::str::from_utf8(&text).ok().and_then(prefix) {
            Some((value, length)) => {
                put_hex(&mut out, &dumps(&value, STYLES[1]));
                out.push_str(&format!(" {length}"));
            }
            None => out.push('-'),
        }
        out.push('\n');
        output.write_all(out.as_bytes()).unwrap();
    }
    output.flush().unwrap();
}
