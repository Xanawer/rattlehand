//! Answers questions about single functions of the runtime, for the tests that compare them with Freehand's: a case in
//! JSON on each line of the input, and its result on a line of the output. Nothing here opens a connection.
//!
//! The first four operations are FreehandR's `examples/provider_cases.rs`.

use rattlehand_json::{json, Value};
use rattlehand_runtime::providers::{anthropic::Anthropic, chat::Chat, convert, responses::Responses, Request};
use rattlehand_runtime::{compaction, http, imagefiles, images, pricing, pyjson, regex::Regex, util};
use std::io::{self, BufRead};
use std::path::Path;

fn text<'a>(case: &'a Value, name: &str) -> &'a str {
    case[name].as_str().unwrap_or_else(|| panic!("a case without {name}"))
}

fn provider(case: &Value) -> Value {
    let request = Request {
        cfg: case["cfg"].as_object().unwrap(),
        prompt: text(case, "prompt"),
        items: case["items"].as_array().unwrap(),
        tools: case["tools"].as_array().unwrap(),
        session_id: case["meta"]["session_id"].as_str().unwrap(),
        home: Path::new(case["h"].as_str().unwrap_or("/nonexistent")),
        compacting: case["_compacting"] == true,
        request_ends: &mut vec![],
        cached: &mut None,
        no_stream_options: &mut (case["_no_stream_options"] == true),
    };
    match text(case, "op") {
        "chat" => Value::Object(Chat.body(&request)),
        "responses" => Value::Object(Responses.body(&request, case["plan"] == true)),
        "anthropic" => Value::Object(Anthropic::params(&request)),
        _ => json!(convert::convert(request.items, text(case, "src"), text(case, "dst")).unwrap()),
    }
}

fn evaluate(case: &Value) -> Value {
    let items = || case["items"].as_array().unwrap();
    match text(case, "op") {
        "match" => json!(Regex::new(text(case, "pattern")).unwrap().captures(text(case, "text"))),
        "replace" => {
            json!(Regex::new(text(case, "pattern")).unwrap().replace_all(text(case, "text"), text(case, "with")))
        }
        "round" => util::float(util::round(case["number"].as_f64().unwrap(), case["places"].as_i64().unwrap() as i32)),
        "retry_after" => json!(http::retry_after(case["text"].as_str())),
        "host" => json!(http::origin(text(case, "text")).map(|(_, host, _)| host)),
        "price" => json!([pricing::base_model(text(case, "model")), pricing::lookup(text(case, "model"))]),
        "splitlines" => json!(util::splitlines(text(case, "text")).collect::<Vec<_>>()),
        "capture" => json!(imagefiles::capture(
            items(),
            case["pending"] == true,
            text(case, "provider"),
            case["cfg"].as_object().unwrap(),
            Path::new(text(case, "h")),
        )),
        "outgoing" => json!(imagefiles::outgoing(items(), text(case, "provider"), Path::new(text(case, "h")))),
        "viewed" => json!(images::viewed_images(&case["before"], &case["after"])),
        "estimate" => {
            let (tokens, before, after) =
                images::estimate_tokens(case["tokens"].as_i64().unwrap(), &case["before"], &case["after"]);
            json!([tokens, before, after])
        }
        "serialize" => json!(compaction::serialize(items(), text(case, "provider"))),
        "overflow" => {
            json!(compaction::overflow(case["status"].as_i64().unwrap() as u16, case["code"].as_str(), text(case, "text")))
        }
        _ => provider(case),
    }
}

fn main() -> io::Result<()> {
    for line in io::stdin().lock().lines() {
        let case = rattlehand_json::from_str(&line?).expect("a case in JSON");
        println!("{}", pyjson::dumps(&evaluate(&case)));
    }
    Ok(())
}
