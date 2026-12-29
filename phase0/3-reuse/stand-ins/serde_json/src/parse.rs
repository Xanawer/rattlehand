use crate::{Error, Map, Number, Result, Value};

/// How deep arrays and objects may nest, as in `serde_json`.
const DEPTH: usize = 128;

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

/// Reads one JSON value, with nothing but space around it. (`serde_json` can read any type; this reads a `Value`.)
pub fn from_str(text: &str) -> Result<Value> {
    let mut reader = Reader { text, at: 0 };
    let value = reader.value(DEPTH)?;
    reader.space();
    if reader.at < text.len() {
        return reader.fail("trailing characters");
    }
    Ok(value)
}

impl Reader<'_> {
    fn fail<T>(&self, what: &'static str) -> Result<T> {
        Err(Error { what, at: self.at })
    }

    fn peek(&self) -> u8 {
        self.text.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn space(&mut self) {
        while matches!(self.peek(), b' ' | b'\n' | b'\r' | b'\t') {
            self.at += 1;
        }
    }

    fn word(&mut self, word: &str, value: Value) -> Result<Value> {
        if !self.text[self.at..].starts_with(word) {
            return self.fail("expected a value");
        }
        self.at += word.len();
        Ok(value)
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        self.space();
        match self.peek() {
            b'n' => self.word("null", Value::Null),
            b't' => self.word("true", Value::Bool(true)),
            b'f' => self.word("false", Value::Bool(false)),
            b'"' => Ok(Value::String(self.string()?)),
            b'-' | b'0'..=b'9' => self.number(),
            b'[' | b'{' if depth == 0 => self.fail("too deep"),
            b'[' => {
                let mut items = Vec::new();
                self.at += 1;
                self.space();
                if self.peek() == b']' {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                loop {
                    items.push(self.value(depth - 1)?);
                    if self.ends(b']')? {
                        return Ok(Value::Array(items));
                    }
                }
            }
            b'{' => {
                let mut fields = Map::new();
                self.at += 1;
                self.space();
                if self.peek() == b'}' {
                    self.at += 1;
                    return Ok(Value::Object(fields));
                }
                loop {
                    self.space();
                    if self.peek() != b'"' {
                        return self.fail("expected a name");
                    }
                    let name = self.string()?;
                    self.space();
                    if self.peek() != b':' {
                        return self.fail("expected a colon");
                    }
                    self.at += 1;
                    let value = self.value(depth - 1)?;
                    fields.insert(name, value);
                    if self.ends(b'}')? {
                        return Ok(Value::Object(fields));
                    }
                }
            }
            _ => self.fail("expected a value"),
        }
    }

    /// Passes a comma, or the `end` of the list.
    fn ends(&mut self, end: u8) -> Result<bool> {
        self.space();
        let next = self.peek();
        if next != b',' && next != end {
            return self.fail("expected a comma or the end");
        }
        self.at += 1;
        Ok(next == end)
    }

    fn digits(&mut self) -> Result<()> {
        let from = self.at;
        while self.peek().is_ascii_digit() {
            self.at += 1;
        }
        if self.at == from { self.fail("expected a digit") } else { Ok(()) }
    }

    fn number(&mut self) -> Result<Value> {
        let from = self.at;
        let negative = self.peek() == b'-';
        if negative {
            self.at += 1;
        }
        let first = self.at;
        self.digits()?;
        if self.text.as_bytes()[first] == b'0' && self.at > first + 1 {
            return self.fail("a zero at the front");
        }
        let mut whole = true;
        if self.peek() == b'.' {
            whole = false;
            self.at += 1;
            self.digits()?;
        }
        if matches!(self.peek(), b'e' | b'E') {
            whole = false;
            self.at += 1;
            if matches!(self.peek(), b'+' | b'-') {
                self.at += 1;
            }
            self.digits()?;
        }
        let text = &self.text[from..self.at];
        // `-0` is a float, as in `serde_json`, since an integer would lose its sign.
        if whole && text != "-0" {
            if let Ok(n) = text.parse::<u64>() {
                return Ok(Value::Number(n.into()));
            }
            if let Ok(n) = text.parse::<i64>() {
                return Ok(Value::Number(n.into()));
            }
        }
        match text.parse::<f64>().ok().and_then(Number::from_f64) {
            Some(number) => Ok(Value::Number(number)),
            None => self.fail("a number out of range"),
        }
    }

    fn unit(&mut self) -> Result<u32> {
        let mut unit = 0;
        for _ in 0..4 {
            let Some(digit) = (self.peek() as char).to_digit(16) else {
                return self.fail("expected a hex digit");
            };
            unit = unit * 16 + digit;
            self.at += 1;
        }
        Ok(unit)
    }

    fn string(&mut self) -> Result<String> {
        let mut out = String::new();
        self.at += 1;
        loop {
            let from = self.at;
            while !matches!(self.peek(), b'"' | b'\\' | 0..=0x1f) {
                self.at += 1;
            }
            out.push_str(&self.text[from..self.at]);
            match self.peek() {
                b'"' => {
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => self.at += 1,
                _ => return self.fail("a control character, or no end, in a string"),
            }
            let escape = self.peek();
            self.at += 1;
            out.push(match escape {
                b'"' | b'\\' | b'/' => escape as char,
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'u' => {
                    let mut unit = self.unit()?;
                    if (0xd800..0xdc00).contains(&unit) && self.text[self.at..].starts_with("\\u") {
                        self.at += 2;
                        let low = self.unit()?;
                        if !(0xdc00..0xe000).contains(&low) {
                            return self.fail("half a surrogate pair");
                        }
                        unit = 0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                    }
                    match char::from_u32(unit) {
                        Some(c) => c,
                        None => return self.fail("half a surrogate pair"),
                    }
                }
                _ => return self.fail("an unknown escape"),
            });
        }
    }
}
