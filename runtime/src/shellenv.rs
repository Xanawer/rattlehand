//! The environment bash commands get (`shell_environment_policy`).
//!
//! Freehand does not sandbox commands, so this is not a security boundary; it keeps API keys and tokens out of
//! commands for people who ask for that, so the model does not see them in a command's output by accident.
//!
//! The core decides which variables pass (`rattlehand_core_environment`). This reads the policy and its patterns, and
//! keeps the values, which may have any bytes.

use crate::util::{python_repr, truthy};
use rattlehand_core_environment::{chosen, default_excludes, Name, Part, Source};
use rattlehand_json::{Map, Value};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

pub const CORE_ENV: &[&str] = &[
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TERM",
    "TMPDIR",
    "USER",
    "TZ",
    "FREEHAND_HOME",
    "FREEHAND_SESSION",
];

/// What stands between the brackets of a pattern, as `fnmatch.translate` of Python 3.12 reads it.
fn brackets(inside: &[char]) -> Part {
    // The hyphens that make a range split the text. One at either end is itself, and so is one right after a range.
    let mut chunks: Vec<Vec<char>> = vec![];
    let (mut from, mut look) = (0, if inside.first() == Some(&'!') { 2 } else { 1 });
    while let Some(at) = inside.iter().skip(look).position(|char| *char == '-') {
        let hyphen = look + at;
        chunks.push(inside[from..hyphen].to_vec());
        from = hyphen + 1;
        look = hyphen + 3;
    }
    match chunks.last_mut() {
        Some(last) if from == inside.len() => last.push('-'),
        _ => chunks.push(inside[from..].to_vec()),
    }
    // Python takes out the ranges that end before they begin, and only then looks for a `!` in front.
    for place in (1..chunks.len()).rev() {
        if chunks[place - 1].last() > chunks[place].first() {
            let rest = chunks.remove(place);
            chunks[place - 1].pop();
            chunks[place - 1].extend(&rest[1..]);
        }
    }
    let mut ranges = vec![];
    let other = chunks[0].first() == Some(&'!');
    if other {
        chunks[0].remove(0);
        if chunks[0].is_empty() && chunks.len() > 1 {
            // Nothing is left for this hyphen to begin a range with.
            ranges.push(('-' as u32, '-' as u32));
        }
    }
    let mut before: Option<char> = None;
    let count = chunks.len();
    for (place, chunk) in chunks.iter().enumerate() {
        let mut singles = chunk.as_slice();
        if let (Some(start), Some((end, rest))) = (before.take(), singles.split_first()) {
            ranges.push((start as u32, *end as u32));
            singles = rest;
        }
        if place + 1 < count {
            if let Some((start, rest)) = singles.split_last() {
                before = Some(*start);
                singles = rest;
            }
        }
        ranges.extend(singles.iter().map(|char| (*char as u32, *char as u32)));
    }
    Part::Among(other, ranges)
}

/// A name pattern: `*`, `?`, `[seq]` and `[!seq]`, as in `fnmatch.fnmatchcase`.
pub fn parts(pattern: &str) -> Vec<Part> {
    let text: Vec<char> = pattern.chars().collect();
    let mut found = vec![];
    let mut i = 0;
    while i < text.len() {
        let char = text[i];
        i += 1;
        found.push(match char {
            '*' => Part::Many,
            '?' => Part::One,
            '[' => {
                // A `]` that comes first, or right after a `!`, belongs to the characters.
                let first = i + usize::from(text.get(i) == Some(&'!'));
                match text.iter().skip(first + 1).position(|char| *char == ']') {
                    Some(at) => {
                        let inside = &text[i..first + 1 + at];
                        i = first + at + 2;
                        brackets(inside)
                    }
                    None => Part::Exactly('[' as u32),
                }
            }
            char => Part::Exactly(char as u32),
        });
    }
    found
}

/// The patterns in a setting, in capitals. Python goes over whatever is there, so a text is a list of its characters.
fn patterns(setting: Option<&Value>) -> Vec<Vec<Part>> {
    let texts: Vec<String> = match setting {
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).map(str::to_uppercase).collect(),
        Some(Value::String(text)) => text.chars().map(|char| char.to_uppercase().collect()).collect(),
        Some(Value::Object(map)) => map.keys().map(|key| key.to_uppercase()).collect(),
        _ => vec![],
    };
    texts.iter().map(|text| parts(text)).collect()
}

/// Python's `str()` of a value.
fn python_text(value: &Value) -> String {
    let inner = |value: &Value| match value {
        Value::String(text) => python_repr(text),
        other => python_text(other),
    };
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Array(list) => format!("[{}]", list.iter().map(inner).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => {
            let field = |(name, value): (&String, &Value)| format!("{}: {}", python_repr(name), inner(value));
            format!("{{{}}}", map.iter().map(field).collect::<Vec<_>>().join(", "))
        }
        Value::Number(_) => value.to_string(),
    }
}

/// Subprocess environment filtering according to `shell_environment_policy`. Defaults to inherit "all" with
/// ignore_default_excludes true; ignore_default_excludes false drops variables matching *KEY*, *SECRET*, *TOKEN*.
pub fn filter_env(env: Vec<(OsString, OsString)>, policy: Option<&Value>) -> Vec<(OsString, OsString)> {
    let policy: &Map = match policy.and_then(Value::as_object) {
        Some(policy) if !policy.is_empty() => policy,
        _ => return env,
    };
    let inherit = policy.get("inherit").filter(|own| truthy(Some(own))).map(python_text).unwrap_or("all".into());
    let mut env = env;
    match inherit.to_lowercase().as_str() {
        "none" => env.clear(),
        "core" => env.retain(|(name, _)| CORE_ENV.iter().any(|core| name.as_bytes() == core.as_bytes())),
        _ => {}
    }
    let names: Vec<Name> = env
        .iter()
        .map(|(name, _)| Name {
            text: name.as_bytes().to_vec(),
            capitals: name.to_string_lossy().to_uppercase().chars().map(|char| char as u32).collect(),
        })
        .collect();
    let mut exclude =
        if policy.get("ignore_default_excludes") == Some(&Value::Bool(false)) { default_excludes() } else { vec![] };
    exclude.extend(patterns(policy.get("exclude")));
    let only = patterns(policy.get("include_only"));
    let set: Vec<(Vec<u8>, Vec<u8>)> = policy
        .get("set")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|set| set.iter())
        .filter(|(_, value)| !value.is_null())
        .map(|(name, value)| (name.as_bytes().to_vec(), python_text(value).into_bytes()))
        .collect();
    let set_names: Vec<Vec<u8>> = set.iter().map(|(name, _)| name.clone()).collect();
    chosen(&names, &exclude, &only, &set_names)
        .into_iter()
        .map(|source| match source {
            Source::Kept(place) => env[place].clone(),
            Source::Given(place) => {
                (OsString::from_vec(set[place].0.clone()), OsString::from_vec(set[place].1.clone()))
            }
        })
        .collect()
}
