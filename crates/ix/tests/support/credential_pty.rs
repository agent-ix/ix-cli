// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Run a native masked prompt with a disposable pair of Linux PTYs.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::fcntl::{OFlag, open};
use nix::poll::{PollFd, PollFlags, poll};
use nix::pty::{grantpt, posix_openpt, ptsname_r, unlockpt};
use nix::sys::stat::Mode;
use nix::sys::termios::tcgetattr;

const PROMPT: &str = "Enter credential value";

struct PromptChild(Child);

impl Drop for PromptChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

pub(super) struct Capture {
    pub(super) status: std::process::ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) terminal: String,
}

pub(super) fn prompt(
    command: &mut Command,
    input: Option<&[u8]>,
    sentinel: &str,
) -> io::Result<Capture> {
    answer(command, PROMPT, input, sentinel)
}

/// Send `input` once the terminal shows `question`.
pub(super) fn answer(
    command: &mut Command,
    question: &str,
    input: Option<&[u8]>,
    sentinel: &str,
) -> io::Result<Capture> {
    let (mut master, slave) = pty()?;
    let (mut input_handle, input_slave) = if input.is_some() {
        (Some(master.try_clone()?), slave.try_clone()?)
    } else {
        let (input_master, input_slave) = pty()?;
        (Some(input_master), input_slave)
    };
    let before = tcgetattr(&slave)?;
    let mut child = PromptChild(
        command
            .stdin(Stdio::from(input_slave))
            .stdout(Stdio::piped())
            .stderr(Stdio::from(slave.try_clone()?))
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut transcript = Vec::new();
    while !String::from_utf8_lossy(&transcript).contains(question) {
        read_available(&mut master, &mut transcript, deadline)?;
    }
    input_handle
        .as_mut()
        .ok_or_else(|| io::Error::other("no input PTY"))?
        .write_all(input.unwrap_or(b"x"))?;
    if input.is_none() {
        while !String::from_utf8_lossy(&transcript).contains('•') {
            read_available(&mut master, &mut transcript, deadline)?;
        }
    }
    drop(input_handle);
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        read_available(&mut master, &mut transcript, deadline)?;
    };
    assert_eq!(
        before,
        tcgetattr(&slave)?,
        "the diagnostic terminal exits in its original mode"
    );
    drop(slave);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    match master.read_to_end(&mut transcript) {
        Ok(_) => (),
        Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => (),
        Err(error) => return Err(error),
    }
    let mut stdout = Vec::new();
    child
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout"))?
        .read_to_end(&mut stdout)?;
    let terminal = String::from_utf8_lossy(&transcript).into_owned();
    assert!(!terminal.contains(sentinel));
    assert!(!String::from_utf8_lossy(&stdout).contains(sentinel));
    Ok(Capture {
        status,
        stdout,
        terminal,
    })
}

fn pty() -> io::Result<(File, File)> {
    let options = OFlag::O_RDWR | OFlag::O_NOCTTY | OFlag::O_CLOEXEC;
    let master = posix_openpt(options)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let slave = open(ptsname_r(&master)?.as_str(), options, Mode::empty())?;
    Ok((File::from(OwnedFd::from(master)), File::from(slave)))
}

fn read_available(
    master: &mut File,
    transcript: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<()> {
    if Instant::now() >= deadline || transcript.len() > 128 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "native credential prompt did not complete within its fixture bounds",
        ));
    }
    let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
    if poll(&mut fds, 50_u16)? > 0 {
        let mut buffer = [0; 4096];
        let read = master.read(&mut buffer)?;
        transcript.extend_from_slice(
            buffer
                .get(..read)
                .ok_or_else(|| io::Error::other("invalid terminal read length"))?,
        );
    }
    Ok(())
}
