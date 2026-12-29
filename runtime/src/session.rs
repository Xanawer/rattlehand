// Copyright 2026 Open Rattle contributors
// Copyright 2026 Rattlehand contributors
// SPDX-License-Identifier: Apache-2.0
// Adapted from Rattle's std/src/process/spawn.rt, and changed. See THIRD_PARTY_NOTICES.md.

//! A program that runs in a session of its own, so that it can be ended together with everything it started.
//!
//! `std::process` can't do this: it has no way to call `setsid`. This starts a child as it does: everything the child
//! needs is made before the `fork`, and between the `fork` and the `execve` the child only makes system calls.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Error, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::{linux, unproved};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const O_CLOEXEC: u32 = 0x8_0000;
const F_SETFD: u32 = 2;
const F_DUPFD_CLOEXEC: u32 = 1030;
const CLOSE_RANGE_CLOEXEC: u32 = 4;
const EPOLL_CTL_ADD: u32 = 1;
const EPOLLIN: u32 = 1;
const WNOHANG: u32 = 1;
const EINTR: isize = -4;
const ENOENT: i32 = 2;
const SIGPIPE: u32 = 13;
pub const SIGKILL: u32 = 9;

/// The child's streams are made from copies with numbers from here on, so that no `dup2` overwrites one it still needs.
const COPIES: u32 = 10;

fn answer(value: isize) -> io::Result<u32> {
    if value < 0 {
        Err(Error::from_raw_os_error(-value as i32))
    } else {
        Ok(value as u32)
    }
}

/// The reading and the writing end of a pipe.
pub fn pipe() -> io::Result<(File, File)> {
    let mut both = [0u8; 8];
    answer(linux::pipe2(&mut both, O_CLOEXEC))?;
    let [reader, writer] = [&both[..4], &both[4..]].map(|end| {
        let number = i32::from_le_bytes([end[0], end[1], end[2], end[3]]);
        File::from(unsafe { OwnedFd::from_raw_fd(number) })
    });
    Ok((reader, writer))
}

fn copy(file: &File) -> io::Result<File> {
    let copy = answer(linux::fcntl_dupfd_cloexec(file.as_raw_fd() as u32, F_DUPFD_CLOEXEC, COPIES))?;
    Ok(unsafe { File::from_raw_fd(copy as i32) })
}

/// Tells when a pipe has something to read, or has ended.
pub struct Watch {
    epoll: File,
}

impl Watch {
    pub fn new(pipe: &File) -> io::Result<Watch> {
        let epoll = answer(linux::epoll_create1(O_CLOEXEC))?;
        let epoll = unsafe { File::from_raw_fd(epoll as i32) };
        let mut event = [0u8; 12];
        event[..4].copy_from_slice(&EPOLLIN.to_le_bytes());
        answer(linux::epoll_ctl_add(epoll.as_raw_fd() as u32, EPOLL_CTL_ADD, pipe.as_raw_fd() as u32, Some(&event)))?;
        Ok(Watch { epoll })
    }

    /// Waits at most this long.
    pub fn ready(&self, wait: Duration) -> io::Result<bool> {
        let mut event = [0u8; 12];
        match linux::epoll_wait(self.epoll.as_raw_fd() as u32, &mut event, 1, wait.as_millis() as u32) {
            EINTR => Ok(false),
            count => Ok(answer(count)? > 0),
        }
    }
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
            return Err(Error::new(io::ErrorKind::InvalidInput, "embedded null byte"));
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
fn candidates(program: &str, environment: &[(OsString, OsString)]) -> Vec<Vec<u8>> {
    let own = [program.as_bytes(), b"\0"].concat();
    if program.contains('/') {
        return vec![own];
    }
    let path = environment.iter().find(|(name, _)| name.as_bytes() == b"PATH");
    let path = path.map_or(&b"/bin:/usr/bin"[..], |(_, value)| value.as_bytes());
    path.split(|byte| *byte == b':')
        .map(|folder| if folder.is_empty() { &b"."[..] } else { folder })
        .map(|folder| [folder, b"/", own.as_slice()].concat())
        .collect()
}

pub struct Session {
    pid: i32,
    /// The status that `wait4` gave. The lock is held while a signal is sent, so that a signal never goes to a number
    /// that Linux has given to another process.
    ended: Mutex<Option<i32>>,
}

/// Why a program did not start.
#[derive(Debug)]
pub struct NotStarted {
    pub why: Error,
    /// Whether it was the folder that could not be used.
    pub folder: bool,
}

impl From<Error> for NotStarted {
    fn from(why: Error) -> Self {
        NotStarted { why, folder: false }
    }
}

impl From<NotStarted> for Error {
    fn from(from: NotStarted) -> Self {
        from.why
    }
}

/// Starts `words[0]` with the arguments `words[1..]` in `folder`. The child has `streams` as its streams 0, 1, 2, ….
pub fn start(
    words: &[String],
    environment: &[(OsString, OsString)],
    folder: Option<&Path>,
    streams: &[&File],
) -> Result<Session, NotStarted> {
    let paths = candidates(&words[0], environment);
    let argv = strings(&words.iter().map(|word| word.as_bytes().to_vec()).collect::<Vec<_>>())?;
    let variable = |(name, value): &(OsString, OsString)| [name.as_bytes(), b"=", value.as_bytes()].concat();
    let envp = strings(&environment.iter().map(variable).collect::<Vec<_>>())?;
    let folder = folder.map(|folder| [folder.as_os_str().as_bytes(), b"\0"].concat());
    let copies = streams.iter().map(|stream| copy(stream)).collect::<io::Result<Vec<_>>>()?;
    let numbers: Vec<u32> = copies.iter().map(|copy| copy.as_raw_fd() as u32).collect();
    // Only the copy may stay open: `report` ends when the last writing end is closed.
    let (mut report, low_report) = pipe()?;
    let child_report = copy(&low_report)?;
    drop(low_report);
    let errors = child_report.as_raw_fd() as u32;

    let pid = unsafe { unproved::fork() };
    if pid == 0 {
        unsafe { run_child(&paths, &argv.table, &envp.table, folder.as_deref(), &numbers, errors) };
    }
    let pid = answer(pid)? as i32;
    drop((copies, child_report));
    let session = Session { pid, ended: Mutex::new(None) };

    // The pipe closes when `execve` works, and has the error's number when it doesn't.
    let mut why = Vec::new();
    report.read_to_end(&mut why)?;
    if let [a, b, c, d, folder] = why[..] {
        session.wait()?;
        let why = Error::from_raw_os_error(i32::from_le_bytes([a, b, c, d]));
        return Err(NotStarted { why, folder: folder != 0 });
    }
    Ok(session)
}

/// The child, from the `fork` to the `execve`. It may not allocate or take a lock: another thread may have held one.
unsafe fn run_child(
    paths: &[Vec<u8>],
    argv: &[u8],
    envp: &[u8],
    folder: Option<&[u8]>,
    streams: &[u32],
    errors: u32,
) -> ! {
    let mut failed = linux::setsid();
    if failed >= 0 {
        // This program ignores SIGPIPE, and a program that it starts should not.
        failed = unsafe { unproved::set_signal_action(SIGPIPE, &[0; 32]) };
    }
    if failed >= 0 {
        failed = unproved::set_signal_mask(2, &[0; 8], None);
    }
    let mut no_folder = false;
    if let (true, Some(folder)) = (failed >= 0, folder) {
        failed = linux::chdir(folder);
        no_folder = failed < 0;
    }
    let mut to = 0;
    while to < streams.len() && failed >= 0 {
        failed = unsafe { linux::dup2(streams[to], to as u32) };
        to += 1;
    }
    let first = streams.len() as u32;
    if failed >= 0 && linux::close_range_cloexec(first, 0xffff_ffff, CLOSE_RANGE_CLOEXEC) < 0 {
        let mut other = first;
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
    let [a, b, c, d] = (-failed as i32).to_le_bytes();
    linux::write(errors, &[a, b, c, d, u8::from(no_folder)]);
    unproved::exit_group_at_once(127);
    std::process::abort()
}

impl Session {
    /// Sends `signal` to every process of the group. It does nothing once `try_wait` has seen the end.
    pub fn signal_all(&self, signal: u32) -> io::Result<()> {
        let ended = self.ended.lock().unwrap();
        if ended.is_none() {
            answer(unproved::kill(-self.pid, signal))?;
        }
        Ok(())
    }

    /// The exit code if the program has ended, or the signal that ended it as a negative number, as in Python.
    pub fn try_wait(&self) -> io::Result<Option<i32>> {
        let mut ended = self.ended.lock().unwrap();
        if ended.is_none() {
            let mut status = [0u8; 4];
            let mut got = EINTR;
            while got == EINTR {
                got = unproved::wait4(self.pid, &mut status, WNOHANG);
            }
            if answer(got)? != 0 {
                let status = i32::from_le_bytes(status);
                *ended = Some(if status & 0x7f == 0 { status >> 8 & 0xff } else { -(status & 0x7f) });
            }
        }
        Ok(*ended)
    }

    /// `try_wait` until this much time has passed.
    pub fn wait_for(&self, wait: Duration) -> io::Result<Option<i32>> {
        let begun = Instant::now();
        let mut pause = Duration::from_millis(1);
        loop {
            let status = self.try_wait()?;
            let left = wait.saturating_sub(begun.elapsed());
            if status.is_some() || left.is_zero() {
                return Ok(status);
            }
            std::thread::sleep(pause.min(left));
            pause = (pause * 2).min(Duration::from_millis(20));
        }
    }

    pub fn wait(&self) -> io::Result<i32> {
        loop {
            if let Some(status) = self.wait_for(Duration::from_secs(1))? {
                return Ok(status);
            }
        }
    }
}
