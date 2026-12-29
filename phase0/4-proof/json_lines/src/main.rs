//! Lets a test drive the proved JSON writer. Each line of standard input is a value in words: `n`, `t`, `f`, `#hex` (a
//! number's digits), `"hex` (text), `[count` and its items, or `{count` and, for each field, its name in hex and its
//! value. Each line of output is the text that the writer gives, in hex.

use rattlehand_json::{write, Json};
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

fn value(words: &[&str], at: &mut usize) -> Json {
    let word = words[*at];
    *at += 1;
    let rest = &word[1..];
    match word.as_bytes()[0] {
        b'n' => Json::Null,
        b't' => Json::Bool(true),
        b'f' => Json::Bool(false),
        b'#' => Json::Number(from_hex(rest)),
        b'"' => Json::Text(from_hex(rest)),
        b'[' => {
            let mut items = Vec::new();
            for _ in 0..rest.parse::<usize>().unwrap() {
                items.push(value(words, at));
            }
            Json::Array(items)
        }
        _ => {
            let mut fields = Vec::new();
            for _ in 0..rest.parse::<usize>().unwrap() {
                let name = from_hex(&words[*at][1..]);
                *at += 1;
                fields.push((name, value(words, at)));
            }
            Json::Object(fields)
        }
    }
}

fn main() {
    let input = io::stdin();
    let mut output = io::stdout();
    for line in input.lock().lines() {
        let line = line.unwrap();
        let words: Vec<&str> = line.split(' ').collect();
        let mut out = Vec::new();
        write(&value(&words, &mut 0), &mut out);
        let mut text = String::new();
        for byte in out {
            for part in [byte / 16, byte % 16] {
                text.push((if part < 10 { b'0' + part } else { b'a' + part - 10 }) as char);
            }
        }
        text.push('\n');
        output.write_all(text.as_bytes()).unwrap();
    }
    output.flush().unwrap();
}
