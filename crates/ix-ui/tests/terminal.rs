// SPDX-License-Identifier: AGPL-3.0-or-later

#![cfg(unix)]

use std::env;
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ix_trace_rs::trace;
use ix_ui::{Capabilities, Prompt, PromptAnswer, PromptKind, Renderer, Theme};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::openpty;
use nix::sys::termios::tcgetattr;

const DRIVER: &str = "IX_UI_TEST_PROMPT_DRIVER";

#[test]
#[trace("FR-048-AC-10")]
#[trace("FR-048-AC-11")]
fn real_terminal_prompt_restores_mode_on_submit_and_escape() -> io::Result<()> {
    if let Ok(mode) = env::var(DRIVER) {
        return prompt_driver(&mode);
    }
    for (mode, input, ending) in [
        ("submit", "private-fixture\r", "? Password ••••••••"),
        ("cancel", "private-fixture\x1b", "? Password «cancelled»"),
        ("output-error", "", "\x1b[?25l"),
    ] {
        let pair = openpty(None, None)?;
        let slave = File::from(pair.slave);
        let before = tcgetattr(&slave)?;
        let mut master = File::from(pair.master);
        let mut child = PromptProcess(
            Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "real_terminal_prompt_restores_mode_on_submit_and_escape",
                ])
                .env(DRIVER, mode)
                .stdin(Stdio::from(slave.try_clone()?))
                .stdout(Stdio::null())
                .stderr(Stdio::from(slave.try_clone()?))
                .spawn()?,
        );
        let mut transcript = Vec::new();
        if !input.is_empty() {
            read_until(&mut master, &mut transcript, "? Password")?;
            master.write_all(input.as_bytes())?;
        }
        read_until(&mut master, &mut transcript, "\x1b[?25h")?;
        let status = child.0.wait()?;
        assert!(status.success(), "{mode} child status: {status}");
        let captured = String::from_utf8_lossy(&transcript);
        assert!(captured.contains(ending), "{mode}: {captured:?}");
        assert!(!captured.contains("private-fixture"));
        assert_eq!(before, tcgetattr(&slave)?);
    }
    Ok(())
}

fn prompt_driver(mode: &str) -> io::Result<()> {
    let renderer = Renderer::new(Capabilities::new(80, true, true, false), Theme::Dark, None);
    let prompt = Prompt {
        message: "Password",
        hint: None,
        kind: PromptKind::Text { masked: true },
    };
    let mut stderr = io::stderr().lock();
    if mode == "output-error" {
        let mut writer = FailFrameOnce {
            writer: &mut stderr,
            writes: 0,
        };
        return match renderer.terminal_prompt(&mut writer, true, prompt) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            _ => Err(io::Error::other("expected the injected output failure")),
        };
    }
    let answer = renderer.terminal_prompt(&mut stderr, true, prompt)?;
    match (mode, answer) {
        ("submit", PromptAnswer::Text(value)) if value == "private-fixture" => Ok(()),
        ("cancel", PromptAnswer::Cancelled) => Ok(()),
        _ => Err(io::Error::other("unexpected prompt answer")),
    }
}

struct FailFrameOnce<'a, W> {
    writer: &'a mut W,
    writes: usize,
}

impl<W: std::io::Write> std::io::Write for FailFrameOnce<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        if self.writes == 2 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.writer.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

struct PromptProcess(Child);

impl Drop for PromptProcess {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn read_until(master: &mut File, transcript: &mut Vec<u8>, expected: &str) -> io::Result<()> {
    let start = Instant::now();
    let limit = Duration::from_secs(5);
    while !String::from_utf8_lossy(transcript).contains(expected) {
        let remaining = limit.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("terminal did not display {expected:?}"),
            ));
        }
        let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
        let timeout = PollTimeout::try_from(remaining).unwrap_or(PollTimeout::MAX);
        if poll(&mut fds, timeout)? == 0 {
            continue;
        }
        let mut chunk = [0; 1024];
        let count = master.read(&mut chunk)?;
        let Some(bytes) = chunk.get(..count) else {
            return Err(io::Error::other("invalid terminal read length"));
        };
        if bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "prompt terminal closed",
            ));
        }
        transcript.extend_from_slice(bytes);
    }
    Ok(())
}
