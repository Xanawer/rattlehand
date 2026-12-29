use crate::{Map, Number, Result};
use std::fmt;
use std::ops::{Index, IndexMut};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map<String, Value>),
}

static NULL: Value = Value::Null;

impl Value {
    pub fn get<I: Place>(&self, place: I) -> Option<&Value> {
        place.of(self)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        match self {
            Value::Object(fields) => fields.get_mut(name),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Map<String, Value>> {
        match self {
            Value::Object(fields) => Some(fields),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Map<String, Value>> {
        match self {
            Value::Object(fields) => Some(fields),
            _ => None,
        }
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }
}

/// A field's name or an item's number.
pub trait Place {
    fn of(self, value: &Value) -> Option<&Value>;
}

impl Place for &str {
    fn of(self, value: &Value) -> Option<&Value> {
        value.as_object().and_then(|fields| fields.get(self))
    }
}

impl Place for usize {
    fn of(self, value: &Value) -> Option<&Value> {
        value.as_array().and_then(|items| items.get(self))
    }
}

/// What isn't there reads as null.
impl<I: Place> Index<I> for Value {
    type Output = Value;
    fn index(&self, place: I) -> &Value {
        place.of(self).unwrap_or(&NULL)
    }
}

/// A write makes the field, and makes an object of null.
impl IndexMut<&str> for Value {
    fn index_mut(&mut self, name: &str) -> &mut Value {
        if let Value::Null = self {
            *self = Value::Object(Map::new());
        }
        match self {
            Value::Object(fields) => fields.entry(name).or_insert(Value::Null),
            _ => panic!("only an object has fields"),
        }
    }
}

impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}

fn quote(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_str("\"")?;
    for c in text.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            '\u{8}' => f.write_str("\\b")?,
            '\u{c}' => f.write_str("\\f")?,
            c if c < ' ' => write!(f, "\\u{:04x}", c as u32)?,
            c => write!(f, "{c}")?,
        }
    }
    f.write_str("\"")
}

/// With no space, as `serde_json` writes it.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Bool(value) => write!(f, "{value}"),
            Value::Number(number) => write!(f, "{number}"),
            Value::String(text) => quote(f, text),
            Value::Array(items) => {
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
            Value::Object(fields) => {
                f.write_str("{")?;
                for (i, (name, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    quote(f, name)?;
                    write!(f, ":{value}")?;
                }
                f.write_str("}")
            }
        }
    }
}

/// What `json!` can take.
pub trait Serialize {
    fn value(&self) -> Value;
}

pub fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    Ok(value.value())
}

// `impl<T: ?Sized> Serialize for &T` would cover the references, but in Rattle a type parameter can't be `str`.
impl Serialize for &str {
    fn value(&self) -> Value {
        Value::String(self.to_string())
    }
}

impl Serialize for String {
    fn value(&self) -> Value {
        Value::String(self.clone())
    }
}

impl Serialize for &String {
    fn value(&self) -> Value {
        Value::String((*self).clone())
    }
}

impl Serialize for Value {
    fn value(&self) -> Value {
        self.clone()
    }
}

impl Serialize for &Value {
    fn value(&self) -> Value {
        (*self).clone()
    }
}

impl Serialize for f64 {
    fn value(&self) -> Value {
        Number::from_f64(*self).map(Value::Number).unwrap_or(Value::Null)
    }
}

impl Serialize for i32 {
    fn value(&self) -> Value {
        Value::Number(Number::from(*self as i64))
    }
}

impl<T: Serialize> Serialize for Vec<T> {
    fn value(&self) -> Value {
        Value::Array(self.iter().map(T::value).collect())
    }
}
