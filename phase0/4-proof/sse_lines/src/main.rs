//! Lets a test drive the proved parser. Each line of standard input is a stream, as its chunks in hex with commas
//! between them. Each line of output is its events, as `name:data` in hex, or `-:data` for an event with no name.

use std::io::{self, BufRead, Write};

fn digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        _ => byte - b'a' + 10,
    }
}

fn from_hex(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        out.push(digit(bytes[i]) * 16 + digit(bytes[i + 1]));
        i += 2;
    }
    out
}

fn to_hex(bytes: &[u8], out: &mut String) {
    for &byte in bytes {
        for part in [byte / 16, byte % 16] {
            out.push((if part < 10 { b'0' + part } else { b'a' + part - 10 }) as char);
        }
    }
}

fn main() {
    let input = io::stdin();
    let mut output = io::stdout();
    for line in input.lock().lines() {
        let line = line.unwrap();
        let chunks: Vec<Vec<u8>> = line.split(',').map(from_hex).collect();
        let mut text = String::new();
        for event in rattlehand_sse::read(&chunks) {
            if !text.is_empty() {
                text.push(' ');
            }
            match &event.name {
                Some(name) => to_hex(name, &mut text),
                None => text.push('-'),
            }
            text.push(':');
            to_hex(&event.body, &mut text);
        }
        text.push('\n');
        output.write_all(text.as_bytes()).unwrap();
    }
    output.flush().unwrap();
}
