//! Freehand's agent: one loop in which the model decides everything, with `bash` as its only tool.
//!
//! Most of this comes from FreehandR, the port to Rust, and follows Freehand 0.2.1. What is proved is in other crates:
//! the JSON writer in `rattlehand_json`, and `rattlehand_core`.

pub mod agent;
pub mod auth;
mod base64;
pub mod calltrace;
pub mod compaction;
pub mod config;
pub mod errors;
pub mod http;
pub mod imagefiles;
pub mod images;
pub mod pricing;
pub mod progress;
pub mod providers;
pub mod pyjson;
pub mod regex;
pub mod session;
mod sha2;
pub mod shellenv;
pub mod util;

pub const VERSION: &str = "0.1.0";
pub const USER_AGENT: &str = "rattlehand/0.1.0";
