use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Positive(u64),
    /// Below 0.
    Negative(i64),
    Float(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Number(Kind);

impl Number {
    pub fn from_f64(value: f64) -> Option<Number> {
        value.is_finite().then_some(Number(Kind::Float(value)))
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            Kind::Positive(n) => i64::try_from(n).ok(),
            Kind::Negative(n) => Some(n),
            Kind::Float(_) => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self.0 {
            Kind::Positive(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self.0 {
            Kind::Positive(n) => Some(n as f64),
            Kind::Negative(n) => Some(n as f64),
            Kind::Float(n) => Some(n),
        }
    }
}

impl From<u64> for Number {
    fn from(n: u64) -> Self {
        Number(Kind::Positive(n))
    }
}

impl From<i64> for Number {
    fn from(n: i64) -> Self {
        if n < 0 { Number(Kind::Negative(n)) } else { Number(Kind::Positive(n as u64)) }
    }
}

/// The shortest digits that read back as `float`, as `1.5e-7`. When two are equally near, the even one is taken, as in
/// Python and `serde_json`. Rattle's `{:e}` may take the other one, as Rust's may.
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

/// A float is laid out as `serde_json` does it: the shortest digits that read back as the same float, in fixed
/// notation from 1e-5 up to 1e16, and as `1.5e-7` or `1e16` outside it.
impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let float = match self.0 {
            Kind::Positive(n) => return write!(f, "{n}"),
            Kind::Negative(n) => return write!(f, "{n}"),
            Kind::Float(n) => n,
        };
        let text = shortest(float);
        let (mantissa, exponent) = text.split_once('e').unwrap();
        let exponent: i32 = exponent.parse().unwrap();
        if !(-5..16).contains(&exponent) {
            return write!(f, "{mantissa}e{exponent}");
        }
        let (sign, mantissa) = match mantissa.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", mantissa),
        };
        let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
        if exponent < 0 {
            return write!(f, "{sign}0.{}{digits}", "0".repeat((-exponent - 1) as usize));
        }
        let whole = exponent as usize + 1;
        if digits.len() <= whole {
            write!(f, "{sign}{digits}{}.0", "0".repeat(whole - digits.len()))
        } else {
            write!(f, "{sign}{}.{}", &digits[..whole], &digits[whole..])
        }
    }
}
