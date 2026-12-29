//! The part of `serde_json` 1.0 that FreehandR's files use, written for Rattle: values whose fields keep their order,
//! the parser, and the `json!` macro. This is not that crate. Only `macros.rs` is taken from it, unchanged.

#[macro_use]
mod macros;
mod map;
mod number;
mod parse;
mod value;

pub use map::{Entry, Map};
pub use number::Number;
pub use parse::from_str;
pub use value::{to_value, Serialize, Value};

/// What went wrong, and the byte where it did.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub what: &'static str,
    pub at: usize,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at byte {}", self.what, self.at)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[doc(hidden)]
pub mod __private {
    pub use std::vec;
}
