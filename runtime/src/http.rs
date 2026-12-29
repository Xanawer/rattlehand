//! HTTP for the model calls: one `curl` for each request, in a session of its own. It takes the place of FreehandR's
//! `http.rs`, whose names it keeps.
//!
//! The headers and the address go to `curl` through a pipe, since every user can read a program's arguments. The body
//! goes through its standard input. The reading side waits for at most `TICK` at a time and looks at the cancel flag
//! in between, so it needs no other thread.

use crate::session::{pipe, start, Session, Watch, SIGKILL};
use crate::util;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(100);
/// The most that is kept of an error's body.
const ERROR_BODY: usize = 4_000_000;

pub const REDIRECT_ERROR: &str = "The API returned a redirect. Configure the final API address instead.";

/// What went wrong below HTTP, in the classes the retry logic needs.
#[derive(Debug, Clone, PartialEq)]
pub enum NetError {
    /// Nothing listens at the address: ECONNREFUSED.
    Refused(String),
    /// The name could not be resolved.
    Dns(String),
    /// No answer in time.
    Timeout(String),
    /// TLS failed; `cert` when the certificate was not accepted (retrying cannot fix that).
    Tls { cert: bool, msg: String },
    /// The network is down or unreachable, a reset, or any other I/O failure.
    Other { connection: bool, msg: String },
}

impl NetError {
    /// `connection_failure`: the network itself, which can come back without a new turn.
    pub fn connection_failure(&self) -> bool {
        matches!(self, NetError::Refused(_) | NetError::Dns(_) | NetError::Other { connection: true, .. })
    }

    /// `_connection_problem`: in words rather than an error's debug text.
    pub fn describe(&self) -> String {
        match self {
            NetError::Refused(_) => "the connection was refused (is the service running at that address?)".into(),
            NetError::Dns(_) => "the service's address could not be found (DNS); check the network or api_base".into(),
            NetError::Timeout(_) => "the service did not answer in time".into(),
            NetError::Tls { msg, .. } => format!("could not reach the service: {msg}"),
            NetError::Other { msg, .. } => {
                if msg.is_empty() {
                    "the connection failed".into()
                } else {
                    format!("the connection failed ({msg})")
                }
            }
        }
    }

    pub fn message(&self) -> &str {
        match self {
            NetError::Refused(m) | NetError::Dns(m) | NetError::Timeout(m) => m,
            NetError::Tls { msg, .. } | NetError::Other { msg, .. } => msg,
        }
    }
}

/// Why a model call's POST did not give a response to read.
#[derive(Debug)]
pub enum PostError {
    /// The service answered with an error status (HTTPStatusError).
    Status { status: u16, body: String, retry_after: Option<f64> },
    Net(NetError),
    Cancelled,
}

/// Why reading a response that had started stopped early.
#[derive(Debug)]
pub enum ReadError {
    Net(NetError),
    /// The connection stayed alive on keep-alives, but no part of the reply came within this limit (StreamStalled).
    Stalled(Duration),
    Cancelled,
}

fn failed(connection: bool, why: impl ToString) -> NetError {
    NetError::Other { connection, msg: why.to_string() }
}

/// `scheme://host:port` of an address. The host is in lower case and without the brackets of an IPv6 address.
pub fn origin(url: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_lowercase();
    let place = rest.split(['/', '?', '#']).next().unwrap_or("");
    let place = place.rsplit('@').next().unwrap_or("");
    let (host, port) = match place.strip_prefix('[').and_then(|inner| inner.split_once(']')) {
        Some((host, port)) => (host, port.strip_prefix(':').unwrap_or("")),
        None => place.split_once(':').unwrap_or((place, "")),
    };
    let default = if scheme == "https" { 443 } else { 80 };
    Some((scheme, host.to_lowercase(), if port.is_empty() { default } else { port.parse().ok()? }))
}

/// This computer itself.
pub fn is_loopback(url: &str) -> bool {
    origin(url).is_some_and(|(_, host, _)| host == "localhost" || host == "::1" || host.starts_with("127."))
}

/// What `curl` meant by its exit code (see its manual), in the classes above.
fn classify(code: i32, said: &str, url: &str) -> NetError {
    let said = said.trim();
    let msg = said.strip_prefix(&format!("curl: ({code}) ")).unwrap_or(said).to_string();
    match code {
        5 | 6 => NetError::Dns(msg),
        // `curl` doesn't say why it could not connect, so this asks once more.
        7 => match origin(url).map(|(_, host, port)| TcpStream::connect((host.as_str(), port))) {
            Some(Err(why)) if why.kind() != io::ErrorKind::ConnectionRefused => failed(true, why),
            _ => NetError::Refused(msg),
        },
        28 => NetError::Timeout(msg),
        51 | 60 | 77 => NetError::Tls { cert: true, msg },
        35 | 53 | 54 | 58 | 59 | 66 | 80 | 82 | 83 | 90 | 91 => NetError::Tls { cert: false, msg },
        18 | 52 | 55 | 56 | 95 | 96 => failed(true, msg),
        _ => failed(false, msg),
    }
}

/// `Retry-After` as seconds: a number, or an HTTP date.
pub fn retry_after(value: Option<&str>) -> Option<f64> {
    let raw = value?.trim();
    let seconds = match raw.parse::<f64>() {
        Ok(seconds) => seconds,
        Err(_) => util::http_date(raw)? as f64 - util::now(),
    };
    seconds.is_finite().then(|| seconds.max(0.0))
}

/// Whether a line of an SSE body belongs to the reply: the `data:` lines of everything but a ping or keepalive event.
fn is_reply_data(line: &[u8]) -> bool {
    fn skip_ws(mut s: &[u8]) -> &[u8] {
        while let Some(&b) = s.first() {
            if b.is_ascii_whitespace() || b == 0x0b {
                s = &s[1..];
            } else {
                break;
            }
        }
        s
    }
    let Some(mut rest) = line.strip_prefix(b"data:") else {
        return false;
    };
    rest = skip_ws(rest);
    let Some(r) = rest.strip_prefix(b"{") else { return true };
    rest = skip_ws(r);
    let Some(r) = rest.strip_prefix(b"\"type\"") else { return true };
    rest = skip_ws(r);
    let Some(r) = rest.strip_prefix(b":") else { return true };
    rest = skip_ws(r);
    !(rest.starts_with(b"\"ping\"") || rest.starts_with(b"\"keepalive\""))
}

/// A running `curl`. Dropping it ends it, and with it the connection.
struct Curl {
    session: Session,
    output: File,
    watch: Watch,
    errors: File,
    url: String,
    idle: Duration,
    /// When something last arrived.
    heard: Instant,
}

impl Drop for Curl {
    fn drop(&mut self) {
        let _ = self.session.signal_all(SIGKILL);
        let _ = self.session.wait();
    }
}

/// A line of `curl`'s config file.
fn option(name: &str, value: &str) -> io::Result<String> {
    if value.chars().any(char::is_control) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a control character in a header or an address"));
    }
    Ok(format!("{name} = \"{}\"\n", value.replace('\\', "\\\\").replace('"', "\\\"")))
}

impl Curl {
    fn start(url: &str, headers: &[(String, String)], body: &[u8], idle: Duration) -> io::Result<Curl> {
        let mut config = option("url", url)?;
        for (name, value) in headers {
            config += &option("header", &format!("{name}: {value}"))?;
        }
        // The headers of Python's `urllib`, and no "Expect", with which `curl` waits for a "100 Continue" before it
        // sends a long body.
        for header in ["Accept-Encoding: identity", "Connection: close", "Accept:", "Expect:"] {
            config += &option("header", header)?;
        }
        if is_loopback(url) {
            config += "noproxy = \"*\"\n";
        }
        // `-q` has to come first: it keeps a `.curlrc` out.
        let words = "curl -q -K /dev/fd/3 -sS -N -g -i --suppress-connect-headers --http1.1 --proto =http,https \
                     --data-binary @-";
        let words: Vec<String> = words.split_whitespace().map(str::to_string).collect();
        let environment: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let (child_input, mut input) = pipe()?;
        let (output, child_output) = pipe()?;
        let (errors, child_errors) = pipe()?;
        let (child_config, mut write_config) = pipe()?;
        let session = start(&words, &environment, None, &[&child_input, &child_output, &child_errors, &child_config])?;
        drop((child_input, child_output, child_errors, child_config));
        let watch = Watch::new(&output)?;
        let curl = Curl { session, output, watch, errors, url: url.to_string(), idle, heard: Instant::now() };
        // `curl` reads all of both before it connects. If it has ended, its exit code says more than a broken pipe.
        let _ = write_config.write_all(config.as_bytes());
        drop(write_config);
        let _ = input.write_all(body);
        Ok(curl)
    }

    /// What arrives within `TICK`: some bytes, no bytes at the end, or `None`.
    fn read(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        if !self.watch.ready(TICK).map_err(|why| failed(false, why))? {
            if self.heard.elapsed() >= self.idle {
                return Err(NetError::Timeout("timed out".into()));
            }
            return Ok(None);
        }
        let mut chunk = vec![0; 16 * 1024];
        let size = self.output.read(&mut chunk).map_err(|why| failed(false, why))?;
        self.heard = Instant::now();
        chunk.truncate(size);
        if size == 0 {
            let code = self.session.wait().map_err(|why| failed(false, why))?;
            if code != 0 {
                let mut said = vec![];
                let _ = self.errors.read_to_end(&mut said);
                return Err(classify(code, &String::from_utf8_lossy(&said), &self.url));
            }
        }
        Ok(Some(chunk))
    }
}

/// A response being read line by line, as it arrives.
pub struct Streamed {
    pub content_type: String,
    pub retry_after: Option<f64>,
    curl: Curl,
    cancel: Arc<AtomicBool>,
    done: bool,
    /// When the last reply data came, and how long keep-alives may go on without any.
    watch: Option<(Instant, Duration)>,
    buf: Vec<u8>,
    pos: usize,
}

impl Streamed {
    /// Count the idle limit of this stream in reply data too, not only in bytes. The read timeout is reset by anything
    /// that arrives, and a service (or a proxy in front of it) that has stopped producing a reply can go on sending
    /// keep-alives for hours. Dropping the stream after the error closes its connection.
    pub fn stall_after(&mut self, limit: Duration) {
        self.watch = Some((Instant::now(), limit));
    }

    fn check_stall(&self) -> Result<(), ReadError> {
        match self.watch {
            Some((seen, limit)) if seen.elapsed() >= limit => Err(ReadError::Stalled(limit)),
            _ => Ok(()),
        }
    }

    /// Notes whether the line is part of the reply.
    fn line_came(&mut self, line: &[u8]) -> Result<(), ReadError> {
        match &mut self.watch {
            Some((seen, _)) if is_reply_data(line) => *seen = Instant::now(),
            _ => self.check_stall()?,
        }
        Ok(())
    }

    /// Reads the next line with its line ending into `out`. Returns `false` at EOF.
    pub fn next_line_into(&mut self, out: &mut Vec<u8>) -> Result<bool, ReadError> {
        out.clear();
        loop {
            let rest = &self.buf[self.pos..];
            if let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
                out.extend_from_slice(&rest[..=end]);
                self.pos += end + 1;
                self.line_came(out)?;
                return Ok(true);
            }
            out.extend_from_slice(rest);
            self.buf.clear();
            self.pos = 0;
            if self.done {
                if !out.is_empty() {
                    self.line_came(out)?;
                }
                return Ok(!out.is_empty());
            }
            if self.cancel.load(Ordering::Relaxed) {
                return Err(ReadError::Cancelled);
            }
            match self.curl.read() {
                Ok(Some(chunk)) => {
                    self.done = chunk.is_empty();
                    self.buf = chunk;
                }
                Ok(None) => self.check_stall()?,
                Err(why) => {
                    self.done = true;
                    return Err(ReadError::Net(why));
                }
            }
        }
    }

    /// The whole remaining body.
    pub fn read_all(&mut self) -> Result<Vec<u8>, ReadError> {
        let mut out = vec![];
        let mut line = Vec::with_capacity(256);
        while self.next_line_into(&mut line)? {
            out.extend_from_slice(&line);
        }
        Ok(out)
    }
}

struct Head {
    status: u16,
    headers: Vec<(String, String)>,
}

impl Head {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(own, _)| own == name).map(|(_, value)| value.as_str())
    }
}

/// The head at the start of `bytes`, once it is whole, and its length.
fn head(bytes: &[u8]) -> Option<(Head, usize)> {
    let length = bytes.windows(4).position(|four| four == b"\r\n\r\n")? + 4;
    let text = String::from_utf8_lossy(&bytes[..length]);
    let mut lines = text.split("\r\n");
    let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_lowercase(), value.trim().to_string()))
        .collect();
    Some((Head { status, headers }, length))
}

/// POST `body` and start reading the answer. `idle` is how long the service may stay silent (the
/// stream_idle_timeout_ms setting); `cancel` stops the wait.
pub fn post_streamed(
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    idle: Duration,
    cancel: Arc<AtomicBool>,
) -> Result<Streamed, PostError> {
    let mut curl = Curl::start(url, headers, &body, idle).map_err(|why| PostError::Net(failed(false, why)))?;
    let mut buf = vec![];
    let answer = loop {
        if let Some((head, length)) = head(&buf) {
            buf.drain(..length);
            // An answer such as "100 Continue" comes before the real one.
            if head.status >= 200 {
                break head;
            }
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(PostError::Cancelled);
        }
        match curl.read().map_err(PostError::Net)? {
            Some(chunk) if chunk.is_empty() => return Err(PostError::Net(failed(true, "the answer has no head"))),
            Some(chunk) => buf.extend_from_slice(&chunk),
            None => {}
        }
    };
    let mut streamed = Streamed {
        content_type: answer.get("content-type").unwrap_or("").to_string(),
        retry_after: retry_after(answer.get("retry-after")),
        curl,
        cancel,
        done: false,
        watch: None,
        buf,
        pos: 0,
    };
    if answer.status < 300 {
        return Ok(streamed);
    }
    let (status, retry_after) = (answer.status, streamed.retry_after);
    if status < 400 {
        return Err(PostError::Status { status, body: REDIRECT_ERROR.into(), retry_after: None });
    }
    let mut body = vec![];
    let mut line = vec![];
    while body.len() < ERROR_BODY {
        match streamed.next_line_into(&mut line) {
            Ok(true) => body.extend_from_slice(&line),
            Err(ReadError::Cancelled) => return Err(PostError::Cancelled),
            // An error that was cut off is still the service's answer.
            Ok(false) | Err(_) => break,
        }
    }
    Err(PostError::Status { status, body: String::from_utf8_lossy(&body).into_owned(), retry_after })
}
