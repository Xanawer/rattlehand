//! Experiment 2: can Rattle run Freehand's shell? `tests/run.py` starts this program, and checks from outside what it
//! says. Usage: probe bash | output SCRIPT | missing | many | stream URL CERTIFICATE_OR_- CANCEL_AFTER_EVENTS

mod session;

use rattlehand_sse::{feed, finish, new, Event};
use session::{describe, start, SIGKILL};
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn read_line(from: &mut impl Read) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while from.read(&mut byte)? == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// Starts `bash` with a child in the background, both deaf to SIGTERM, and kills the two together.
fn bash() -> io::Result<()> {
    let script = "trap '' TERM; sleep 987 & echo $$ $! $(ps -o sid= -p $$) $(ps -o sid= -p $!) $(ps -o sid= -p $PPID); wait";
    let mut started = start(&["bash", "-c", script])?;
    println!("pid {}", started.session.pid());
    println!("said {}", read_line(&mut started.output)?);
    io::stdout().flush()?;
    // The test looks at the two while they live, and then writes a line.
    read_line(&mut io::stdin().lock())?;
    let begun = Instant::now();
    started.session.signal_all(SIGKILL)?;
    let status = started.session.wait()?;
    // The background child had the pipe open too, so the end of the output shows that it is gone.
    let mut rest = Vec::new();
    started.output.read_to_end(&mut rest)?;
    println!("ended {} after {} ms", describe(status), begun.elapsed().as_millis());
    Ok(())
}

fn output(script: &str) -> io::Result<()> {
    let started = start(&["bash", "-c", script])?;
    drop(started.stdin);
    let mut output = started.output;
    let mut text = Vec::new();
    output.read_to_end(&mut text)?;
    io::stdout().write_all(&text)?;
    println!("{}", describe(started.session.wait()?));
    Ok(())
}

/// Starts programs from eight threads that also allocate, since a `fork` copies whatever locks they hold.
fn many() -> io::Result<()> {
    let right = Arc::new(AtomicUsize::new(0));
    let threads: Vec<_> = (0..8)
        .map(|thread| {
            let right = right.clone();
            std::thread::spawn(move || {
                for turn in 0..40 {
                    let word = format!("{thread}-{turn}-{}", "x".repeat(turn * 50));
                    let Ok(mut started) = start(&["cat"]) else { continue };
                    let sent = started.stdin.write_all(word.as_bytes()).is_ok();
                    drop(started.stdin);
                    let mut text = String::new();
                    let read = started.output.read_to_string(&mut text).is_ok();
                    if sent && read && text == word && started.session.wait().ok() == Some(0) {
                        right.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    println!("{} of 320 right", right.load(Ordering::SeqCst));
    Ok(())
}

fn show(event: &Event, begun: Instant) {
    let name = event.name.as_ref().map(|name| String::from_utf8_lossy(name).into_owned());
    println!(
        "event {} {} {}",
        begun.elapsed().as_millis(),
        name.unwrap_or("-".into()),
        String::from_utf8_lossy(&event.body)
    );
}

/// Posts a request with `curl` and prints each event as it arrives. After `cancel_after` events (0 for never) another
/// thread kills `curl`.
fn stream(url: &str, certificate: &str, cancel_after: usize) -> io::Result<()> {
    let key = std::env::var("PROBE_KEY").unwrap_or_default();
    let body = std::env::temp_dir().join(format!("probe-{}.json", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&body)?;
    file.write_all(b"{\"stream\": true}")?;
    drop(file);
    let at_body = format!("@{}", body.display());
    // `-q` has to come first: it keeps a `.curlrc` out. The key goes through standard input, so it isn't in the
    // list of processes.
    let mut words = vec!["curl", "-q", "-sS", "-N", "--fail-with-body", "--max-time", "60", "-X", "POST", "-H", "@-"];
    words.extend_from_slice(&["-H", "Content-Type: application/json", "--data-binary", &at_body]);
    if certificate != "-" {
        words.extend_from_slice(&["--cacert", certificate]);
    }
    words.push(url);
    let mut started = start(&words)?;
    writeln!(started.stdin, "Authorization: Bearer {key}")?;
    drop(started.stdin);

    let begun = Instant::now();
    let session = Arc::new(started.session);
    let seen = Arc::new(AtomicUsize::new(0));
    let killed_at = Arc::new(AtomicUsize::new(0));
    println!("curl {}", session.pid());
    let canceller = (cancel_after > 0).then(|| {
        let (session, seen, killed_at) = (session.clone(), seen.clone(), killed_at.clone());
        std::thread::spawn(move || {
            while seen.load(Ordering::SeqCst) < cancel_after {
                std::thread::sleep(Duration::from_millis(1));
            }
            killed_at.store(begun.elapsed().as_millis() as usize, Ordering::SeqCst);
            session.signal_all(SIGKILL).unwrap();
        })
    });

    let mut parser = new();
    let mut chunk = [0u8; 4096];
    let mut raw = Vec::new();
    loop {
        let size = started.output.read(&mut chunk)?;
        if size == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..size]);
        let (next, events) = feed(parser, &chunk[..size]);
        parser = next;
        for event in &events {
            show(event, begun);
            io::stdout().flush()?;
            seen.fetch_add(1, Ordering::SeqCst);
        }
    }
    let end = begun.elapsed().as_millis() as usize;
    if let Some(event) = finish(parser) {
        show(&event, begun);
    }
    let status = session.wait()?;
    if let Some(canceller) = canceller {
        canceller.join().unwrap();
        println!("cancelled, and the reading ended {} ms later", end - killed_at.load(Ordering::SeqCst));
    }
    if seen.load(Ordering::SeqCst) == 0 {
        println!("said {}", String::from_utf8_lossy(&raw).trim_end());
    }
    println!("end {end} {}", describe(status));
    std::fs::remove_file(&body)
}

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        ["bash"] => bash(),
        ["output", script] => output(script),
        ["missing"] => {
            match start(&["no-such-program"]) {
                Ok(_) => println!("started"),
                Err(why) => println!("refused: {:?} {:?}", why.kind(), why.raw_os_error()),
            }
            Ok(())
        }
        ["many"] => many(),
        ["stream", url, certificate, cancel_after] => stream(url, certificate, cancel_after.parse().unwrap()),
        _ => {
            eprintln!("see the top of src/main.rs");
            std::process::exit(2)
        }
    };
    if let Err(why) = result {
        println!("error: {why}");
        std::process::exit(1);
    }
}
