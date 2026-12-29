//! Lets a test compare FreehandR's files with Python. Each line of standard input is a command and JSON text:
//!
//! - `dumps JSON` answers with the text in each of the five styles, joined by U+001F.
//! - `convert FROM TO JSON` answers with the converted transcript.

use rattlehand_reuse::pyjson::{self, to_string, COMPACT, DEFAULT, FILE, FILE_ASCII, UNICODE};
use rattlehand_reuse::runtime::providers::convert::convert;
use serde_json::{from_str, Value};
use std::io::{self, BufRead, Write};

fn main() {
    let input = io::stdin();
    let mut output = io::stdout().lock();
    for line in input.lock().lines() {
        let line = line.unwrap();
        let (command, rest) = line.split_once(' ').unwrap();
        let answer = if command == "dumps" {
            match from_str(rest) {
                Ok(value) => [DEFAULT, UNICODE, COMPACT, FILE, FILE_ASCII]
                    .map(|style| to_string(&value, style).replace('\n', "\u{1e}"))
                    .join("\u{1f}"),
                Err(why) => format!("error: {why}"),
            }
        } else {
            let (from, rest) = rest.split_once(' ').unwrap();
            let (to, rest) = rest.split_once(' ').unwrap();
            match from_str(rest) {
                Ok(Value::Array(items)) => match convert(&items, from, to) {
                    Some(items) => pyjson::dumps(&Value::Array(items)),
                    None => "none".to_string(),
                },
                _ => "error".to_string(),
            }
        };
        writeln!(output, "{answer}").unwrap();
    }
}
