//! What `serde_json` calls these: how the ported code reads and makes values. In Rattle no trait may have `str` or a
//! slice as its argument, so there is one `Serialize` for each kind of value that `json!` is given.

use crate::python::float_repr;
use crate::{Map, Number, Value};
use std::fmt;
use std::ops::{Index, IndexMut};

static NULL: Value = Value::Null;

impl Number {
    /// `None` for the floats that JSON has no text for. (Python writes them as `NaN` and `Infinity`.)
    pub fn from_f64(value: f64) -> Option<Number> {
        value.is_finite().then(|| Number { text: float_repr(value) })
    }

    fn is_whole(&self) -> bool {
        self.text.bytes().all(|byte| byte == b'-' || byte.is_ascii_digit())
    }

    pub fn is_f64(&self) -> bool {
        !self.is_whole()
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.text.parse().ok()
    }

    pub fn as_u64(&self) -> Option<u64> {
        self.text.parse().ok()
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self.text.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            text => text.parse().ok(),
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

macro_rules! whole {
    ($($kind:ty)*) => {
        $(
            impl From<$kind> for Number {
                fn from(n: $kind) -> Self {
                    Number { text: n.to_string() }
                }
            }
            impl From<$kind> for Value {
                fn from(n: $kind) -> Self {
                    Value::Number(n.into())
                }
            }
            impl Serialize for $kind {
                fn value(&self) -> Value {
                    Value::from(*self)
                }
            }
        )*
    };
}

whole!(i32 i64 u16 u32 u64 usize);

impl Value {
    pub fn get<I: Place>(&self, place: I) -> Option<&Value> {
        place.of(self)
    }

    pub fn get_mut<I: Place>(&mut self, place: I) -> Option<&mut Value> {
        place.of_mut(self)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<&Number> {
        match self {
            Value::Number(number) => Some(number),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.as_number().and_then(Number::as_i64)
    }

    pub fn as_u64(&self) -> Option<u64> {
        self.as_number().and_then(Number::as_u64)
    }

    pub fn as_f64(&self) -> Option<f64> {
        self.as_number().and_then(Number::as_f64)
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

    pub fn as_object(&self) -> Option<&Map> {
        match self {
            Value::Object(fields) => Some(fields),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Map> {
        match self {
            Value::Object(fields) => Some(fields),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn is_boolean(&self) -> bool {
        matches!(self, Value::Bool(_))
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Value::Number(_))
    }

    pub fn is_f64(&self) -> bool {
        self.as_number().is_some_and(Number::is_f64)
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Value::Array(_))
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    /// Takes the value and leaves null.
    pub fn take(&mut self) -> Value {
        std::mem::replace(self, Value::Null)
    }
}

impl Default for Value {
    fn default() -> Self {
        Value::Null
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a == b,
            _ => false,
        }
    }
}

impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}

impl PartialEq<bool> for Value {
    fn eq(&self, other: &bool) -> bool {
        self.as_bool() == Some(*other)
    }
}

/// A field's name or an item's number.
pub trait Place {
    fn of(self, value: &Value) -> Option<&Value>;
    fn of_mut(self, value: &mut Value) -> Option<&mut Value>;
}

impl Place for &str {
    fn of(self, value: &Value) -> Option<&Value> {
        value.as_object().and_then(|fields| fields.get(self))
    }

    fn of_mut(self, value: &mut Value) -> Option<&mut Value> {
        value.as_object_mut().and_then(|fields| fields.get_mut(self))
    }
}

impl Place for &String {
    fn of(self, value: &Value) -> Option<&Value> {
        self.as_str().of(value)
    }

    fn of_mut(self, value: &mut Value) -> Option<&mut Value> {
        self.as_str().of_mut(value)
    }
}

impl Place for usize {
    fn of(self, value: &Value) -> Option<&Value> {
        value.as_array().and_then(|items| items.get(self))
    }

    fn of_mut(self, value: &mut Value) -> Option<&mut Value> {
        value.as_array_mut().and_then(|items| items.get_mut(self))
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

impl IndexMut<&String> for Value {
    fn index_mut(&mut self, name: &String) -> &mut Value {
        &mut self[name.as_str()]
    }
}

impl Index<&str> for Map {
    type Output = Value;
    fn index(&self, name: &str) -> &Value {
        self.get(name).unwrap_or(&NULL)
    }
}

impl IndexMut<&str> for Map {
    fn index_mut(&mut self, name: &str) -> &mut Value {
        self.entry(name).or_insert(Value::Null)
    }
}

pub enum Entry<'a> {
    Occupied(&'a mut Value),
    Vacant(&'a mut Map, String),
}

impl<'a> Entry<'a> {
    pub fn or_insert(self, value: Value) -> &'a mut Value {
        self.or_insert_with(|| value)
    }

    pub fn or_insert_with(self, value: impl FnOnce() -> Value) -> &'a mut Value {
        match self {
            Entry::Occupied(found) => found,
            Entry::Vacant(map, name) => {
                map.fields.push((name, value()));
                &mut map.fields.last_mut().unwrap().1
            }
        }
    }
}

/// A look-up reads the fields one by one: the objects here are small, and this keeps their order.
impl Map {
    pub fn new() -> Self {
        Map { fields: Vec::new() }
    }

    pub fn with_capacity(fields: usize) -> Self {
        Map { fields: Vec::with_capacity(fields) }
    }

    fn place(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|(own, _)| own == name)
    }

    pub fn insert(&mut self, name: String, value: Value) -> Option<Value> {
        match self.place(&name) {
            Some(at) => Some(std::mem::replace(&mut self.fields[at].1, value)),
            None => {
                self.fields.push((name, value));
                None
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.place(name).map(|at| &self.fields[at].1)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        match self.place(name) {
            Some(at) => Some(&mut self.fields[at].1),
            None => None,
        }
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.place(name).is_some()
    }

    /// The other fields keep their order, as in Python.
    pub fn remove(&mut self, name: &str) -> Option<Value> {
        self.place(name).map(|at| self.fields.remove(at).1)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&String, &mut Value) -> bool) {
        self.fields.retain_mut(|(name, value)| keep(name, value));
    }

    pub fn entry(&mut self, name: impl Into<String>) -> Entry<'_> {
        let name = name.into();
        match self.place(&name) {
            Some(at) => Entry::Occupied(&mut self.fields[at].1),
            None => Entry::Vacant(self, name),
        }
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn clear(&mut self) {
        self.fields.clear();
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&String, &Value)> {
        self.fields.iter().map(|(name, value)| (name, value))
    }

    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = (&String, &mut Value)> {
        self.fields.iter_mut().map(|(name, value)| (&*name, value))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &String> {
        self.fields.iter().map(|(name, _)| name)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Value> {
        self.fields.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Value> {
        self.fields.iter_mut().map(|(_, value)| value)
    }
}

impl Default for Map {
    fn default() -> Self {
        Map::new()
    }
}

/// The order says nothing about whether two maps are equal, as in Python.
impl PartialEq for Map {
    fn eq(&self, other: &Self) -> bool {
        self.fields.len() == other.fields.len()
            && self.fields.iter().all(|(name, value)| other.get(name) == Some(value))
    }
}

impl fmt::Debug for Map {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", Value::Object(self.clone()))
    }
}

impl IntoIterator for Map {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.fields.into_iter()
    }
}

pub struct Fields<'a> {
    rest: std::slice::Iter<'a, (String, Value)>,
}

impl<'a> Iterator for Fields<'a> {
    type Item = (&'a String, &'a Value);
    fn next(&mut self) -> Option<Self::Item> {
        self.rest.next().map(|(name, value)| (name, value))
    }
}

impl<'a> IntoIterator for &'a Map {
    type Item = (&'a String, &'a Value);
    type IntoIter = Fields<'a>;
    fn into_iter(self) -> Fields<'a> {
        Fields { rest: self.fields.iter() }
    }
}

impl Extend<(String, Value)> for Map {
    fn extend<T: IntoIterator<Item = (String, Value)>>(&mut self, fields: T) {
        for (name, value) in fields {
            self.insert(name, value);
        }
    }
}

impl FromIterator<(String, Value)> for Map {
    fn from_iter<T: IntoIterator<Item = (String, Value)>>(fields: T) -> Self {
        let mut map = Map::new();
        map.extend(fields);
        map
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Number::from_f64(value).map(Value::Number).unwrap_or(Value::Null)
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Value::String(text)
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Value::String(text.to_string())
    }
}

impl From<&String> for Value {
    fn from(text: &String) -> Self {
        Value::String(text.clone())
    }
}

impl From<Vec<Value>> for Value {
    fn from(items: Vec<Value>) -> Self {
        Value::Array(items)
    }
}

impl From<Map> for Value {
    fn from(map: Map) -> Self {
        Value::Object(map)
    }
}

impl FromIterator<Value> for Value {
    fn from_iter<T: IntoIterator<Item = Value>>(items: T) -> Self {
        Value::Array(items.into_iter().collect())
    }
}

/// What `json!` can take.
pub trait Serialize {
    fn value(&self) -> Value;
}

pub fn to_value<T: Serialize>(value: &T) -> crate::Result<Value> {
    Ok(value.value())
}

macro_rules! cloned {
    ($($kind:ty)*) => {
        $(
            impl Serialize for $kind {
                fn value(&self) -> Value {
                    Value::from(self.clone())
                }
            }
            impl Serialize for &$kind {
                fn value(&self) -> Value {
                    Value::from((*self).clone())
                }
            }
        )*
    };
}

cloned!(bool f64 String Map);

// `impl<T: ?Sized> Serialize for &T` would cover the references, but in Rattle a type parameter can't be `str`.
impl Serialize for &str {
    fn value(&self) -> Value {
        Value::from(*self)
    }
}

impl Serialize for &&str {
    fn value(&self) -> Value {
        Value::from(**self)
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

impl<T: Serialize> Serialize for Option<T> {
    fn value(&self) -> Value {
        match self {
            Some(value) => value.value(),
            None => Value::Null,
        }
    }
}

impl<T: Serialize> Serialize for Vec<T> {
    fn value(&self) -> Value {
        Value::Array(self.iter().map(|item| item.value()).collect())
    }
}

impl<T: Serialize> Serialize for &[T] {
    fn value(&self) -> Value {
        Value::Array(self.iter().map(|item| item.value()).collect())
    }
}

impl<T: Serialize> Serialize for &Vec<T> {
    fn value(&self) -> Value {
        Value::Array(self.iter().map(|item| item.value()).collect())
    }
}
