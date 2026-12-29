// Copyright 2026 Open Rattle contributors
// Copyright 2026 Rattlehand contributors
// SPDX-License-Identifier: Apache-2.0
// Adapted from Rattle's std/src/process/spawn.rt, and changed. See THIRD_PARTY_NOTICES.md.

//! A program that runs in a session of its own, so that it can be ended together with everything it started.
//!
//! `std::process` can't do this: it has no way to call `setsid`. This starts a child
//! as it does: everything the child needs is made before the `fork`, and between the `fork` and the `execve` the child
//! only makes system calls.

use std::fs::File;
use std::io::{self, Error, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::{linux, unproved};
use std::sync::Mutex;
use std::time::Duration;

const O_CLOEXEC: u32 = 0x8_0000;
const F_SETFD: u32 = 2;
const F_DUPFD_CLOEXEC: u32 = 1030;
const CLOSE_RANGE_CLOEXEC: u32 = 4;
const WNOHANG: u32 = 1;
const EINTR: isize = -4;
const ENOENT: i32 = 2;
const SIGPIPE: u32 = 13;
pub const SIGKILL: u32 = 9;

fn answer(value: isize) -> io::Result<u32> {
    if value < 0 {
        Err(Error::from_raw_os_error(-value as i32))
    } else {
        Ok(value as u32)
    }
}

/// The reading and the writing end of a pipe. Both are above 2, so the child's `dup2` can't overwrite one.
fn pipe() -> io::Result<(File, File)> {
    let mut both = [0u8; 8];
    answer(linux::pipe2(&mut both, O_CLOEXEC))?;
    let ends = [&both[..4], &both[4..]].map(|end| {
        let number = i32::from_le_bytes([end[0], end[1], end[2], end[3]]);
        unsafe { OwnedFd::from_raw_fd(number) }
    });
    let [reader, writer] = ends;
    Ok((above_two(reader)?, above_two(writer)?))
}

fn above_two(end: OwnedFd) -> io::Result<File> {
    if end.as_raw_fd() > 2 {
        return Ok(File::from(end));
    }
    let copy = answer(linux::fcntl_dupfd_cloexec(end.as_raw_fd() as u32, F_DUPFD_CLOEXEC, 3))?;
    Ok(unsafe { File::from_raw_fd(copy as i32) })
}

/// Strings for `execve`, each with a zero at its end, and the table of their addresses.
struct Strings {
    _bytes: Vec<u8>,
    table: Vec<u8>,
}

fn strings(all: &[Vec<u8>]) -> io::Result<Strings> {
    let mut bytes = Vec::new();
    let mut starts = Vec::new();
    for one in all {
        if one.contains(&0) {
            return Err(Error::new(io::ErrorKind::InvalidInput, "a zero byte in an argument or a variable"));
        }
        starts.push(bytes.len());
        bytes.extend_from_slice(one);
        bytes.push(0);
    }
    let base = bytes.as_ptr() as usize;
    let mut table = Vec::new();
    for start in starts {
        table.extend_from_slice(&(base + start).to_le_bytes());
    }
    table.extend_from_slice(&[0; 8]);
    Ok(Strings { _bytes: bytes, table })
}

/// Where `program` may be: itself if it has a slash, and otherwise in each folder of `PATH`.
fn candidates(program: &str) -> Vec<Vec<u8>> {
    let mut paths = Vec::new();
    if program.contains('/') {
        paths.push(format!("{program}\0").into_bytes());
    } else {
        for folder in std::env::var("PATH").unwrap_or_default().split(':') {
            let folder = if folder.is_empty() { "." } else { folder };
            paths.push(format!("{folder}/{program}\0").into_bytes());
        }
    }
    paths
}

pub struct Session {
    pid: i32,
    /// The status that `wait4` gave. The lock is held while a signal is sent, so that a signal never goes to a number
    /// that Linux has given to another process.
    ended: Mutex<Option<i32>>,
}

pub struct Started {
    pub session: Session,
    pub stdin: File,
    /// What the program writes to its standard output and its standard error.
    pub output: File,
}

/// Starts `words[0]` with the arguments `words[1..]` and this program's environment.
pub fn start(words: &[&str]) -> io::Result<Started> {
    let paths = candidates(words[0]);
    let argv = strings(&words.iter().map(|word| word.as_bytes().to_vec()).collect::<Vec<_>>())?;
    let environment: Vec<Vec<u8>> =
        std::env::vars().map(|(name, value)| format!("{name}={value}").into_bytes()).collect();
    let envp = strings(&environment)?;
    let (child_stdin, stdin) = pipe()?;
    let (output, child_output) = pipe()?;
    let (mut report, child_report) = pipe()?;
    let streams = [child_stdin.as_raw_fd() as u32, child_output.as_raw_fd() as u32, child_output.as_raw_fd() as u32];
    let errors = child_report.as_raw_fd() as u32;

    let pid = unsafe { unproved::fork() };
    if pid == 0 {
        unsafe { run_child(&paths, &argv.table, &envp.table, &streams, errors) };
    }
    let pid = answer(pid)? as i32;
    drop((child_stdin, child_output, child_report));
    let session = Session { pid, ended: Mutex::new(None) };

    // The pipe closes when `execve` works, and has the error's number when it doesn't.
    let mut why = Vec::new();
    report.read_to_end(&mut why)?;
    if why.len() == 4 {
        session.wait()?;
        return Err(Error::from_raw_os_error(i32::from_le_bytes([why[0], why[1], why[2], why[3]])));
    }
    Ok(Started { session, stdin, output })
}

/// The child, from the `fork` to the `execve`. It may not allocate or take a lock: another thread may have held one.
unsafe fn run_child(paths: &[Vec<u8>], argv: &[u8], envp: &[u8], streams: &[u32; 3], errors: u32) -> ! {
    let mut failed = linux::setsid();
    if failed >= 0 {
        // This program ignores SIGPIPE, and a program that it starts should not.
        failed = unsafe { unproved::set_signal_action(SIGPIPE, &[0; 32]) };
    }
    if failed >= 0 {
        failed = unproved::set_signal_mask(2, &[0; 8], None);
    }
    let mut to = 0;
    while to < 3 && failed >= 0 {
        failed = unsafe { linux::dup2(streams[to], to as u32) };
        to += 1;
    }
    if failed >= 0 && linux::close_range_cloexec(3, 0xffff_ffff, CLOSE_RANGE_CLOEXEC) < 0 {
        let mut other = 3;
        while other < 4096 {
            linux::fcntl_setfd(other, F_SETFD, 1);
            other += 1;
        }
    }
    let mut at = 0;
    while at < paths.len() && failed >= 0 {
        let result = unsafe { unproved::execve(paths[at].as_slice(), argv, envp) };
        at += 1;
        // A folder without the program is no failure while there are others.
        if result != -(ENOENT as isize) || at == paths.len() {
            failed = result;
        }
    }
    linux::write(errors, &(-failed as i32).to_le_bytes());
    unproved::exit_group_at_once(127);
    std::process::abort()
}

impl Session {
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Sends `signal` to every process of the group. It does nothing once `try_wait` has seen the end.
    pub fn signal_all(&self, signal: u32) -> io::Result<()> {
        let ended = self.ended.lock().unwrap();
        if ended.is_none() {
            answer(unproved::kill(-self.pid, signal))?;
        }
        Ok(())
    }

    /// The status, as `wait4` writes it, if the program has ended.
    pub fn try_wait(&self) -> io::Result<Option<i32>> {
        let mut ended = self.ended.lock().unwrap();
        if ended.is_none() {
            let mut status = [0u8; 4];
            let mut got = EINTR;
            while got == EINTR {
                got = unproved::wait4(self.pid, &mut status, WNOHANG);
            }
            if answer(got)? != 0 {
                *ended = Some(i32::from_le_bytes(status));
            }
        }
        Ok(*ended)
    }

    pub fn wait(&self) -> io::Result<i32> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// A status in words: `exit N` or `signal N`.
pub fn describe(status: i32) -> String {
    if status & 0x7f == 0 {
        format!("exit {}", (status >> 8) & 0xff)
    } else {
        format!("signal {}", status & 0x7f)
    }
}
