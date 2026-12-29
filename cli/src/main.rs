//! The program. It has one task so far: to run a session that is laid out in a folder, as Freehand does in a container.

use rattlehand_runtime::{agent, VERSION};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const USAGE: &str = "\
usage: rattlehand [FOLDER]

Works on the task in FOLDER (default: $FREEHAND_SESSION, or /freehand) until the model replies without a tool call.
The folder holds task.md, prompt.md and config.json, as Freehand's container mode lays them out. If a run was there
before, this goes on with it.

  -h, --help       show this text
  -V, --version    show the version

Exit codes: 0 when a stop condition was reached, 1 for an error, 2 when another process runs the session or the
arguments are wrong.";

/// Sets the flag at an interrupt. A second interrupt ends the program at once.
fn watch_interrupts() -> Arc<AtomicBool> {
    use std::signal::{Signal, Signals};
    let cancel = Arc::new(AtomicBool::new(false));
    let seen = cancel.clone();
    // This has to come before any thread.
    let signals = Signals::new(&[Signal::Interrupt]).expect("cannot watch for an interrupt");
    std::thread::spawn(move || {
        while signals.wait().is_ok() {
            if seen.swap(true, Ordering::Relaxed) {
                std::process::exit(130);
            }
        }
    });
    cancel
}

fn main() {
    let mut folder = None;
    for word in std::env::args_os().skip(1) {
        match word.to_str() {
            Some("-h" | "--help") => return println!("{USAGE}"),
            Some("-V" | "--version") => return println!("rattlehand {VERSION}"),
            _ if folder.is_none() && !word.to_string_lossy().starts_with('-') => folder = Some(PathBuf::from(word)),
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let named = std::env::var_os("FREEHAND_SESSION").filter(|name| !name.is_empty()).map(PathBuf::from);
    let folder = folder.or(named).unwrap_or_else(|| PathBuf::from("/freehand"));
    std::process::exit(agent::run_session(&folder, watch_interrupts()));
}
