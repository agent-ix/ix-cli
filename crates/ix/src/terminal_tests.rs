// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Mixed-terminal fixtures using the host's invocation composition.

use std::env;
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::trace;
use ix_ui::{
    FrameStatus, PhaseRow, PhaseSnapshot, PhaseState, Prompt, PromptAnswer, PromptKind, Record,
};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::{Winsize, openpty};
use nix::sys::termios::tcgetattr;

const DRIVER: &str = "IX_UI_TEST_PROMPT_DRIVER";
const FIXTURE: &str = "terminal::tests::mixed_terminal_restores_progress_and_prompt";

#[test]
#[trace("FR-048-AC-10", "FR-048-AC-11", "FR-048-AC-12", "FR-051-AC-4")]
fn mixed_terminal_restores_progress_and_prompt() -> io::Result<()> {
    if let Ok(mode) = env::var(DRIVER) {
        return prompt_driver(&mode);
    }
    for (mode, input, ending) in [
        ("submit", "private-fixture\r", "? Password ••••••••"),
        ("cancel", "private-fixture\x1b", "? Password «cancelled»"),
        ("interrupt", "\x03", "? Password «cancelled»"),
        ("output-error", "", "\x1b[?25l"),
        ("machine", "", "[T+0.0s] auth: initial phase running"),
    ] {
        let pair = openpty(
            Some(&Winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )?;
        let slave = File::from(pair.slave);
        let before = tcgetattr(&slave)?;
        let mut master = File::from(pair.master);
        let mut child = PromptProcess(
            Command::new(env::current_exe()?)
                .args(["--exact", FIXTURE, "--color", "never"])
                .env(DRIVER, mode)
                .env("TERM", "xterm-256color")
                .env("NO_COLOR", "1")
                .stdin(Stdio::from(slave.try_clone()?))
                .stdout(Stdio::piped())
                .stderr(Stdio::from(slave.try_clone()?))
                .spawn()?,
        );
        let mut transcript = Vec::new();
        if !input.is_empty() {
            read_until(&mut master, &mut transcript, "? Password")?;
            master.write_all(input.as_bytes())?;
        }
        read_until(&mut master, &mut transcript, "Fixture complete.")?;
        let status = child.0.wait()?;
        assert!(status.success(), "{mode} child status: {status}");
        let captured = String::from_utf8_lossy(&transcript);
        assert!(captured.contains(ending), "{mode}: {captured:?}");
        assert!(!captured.contains("private-fixture"));
        if mode == "machine" {
            assert!(!captured.contains('\x1b'));
        } else {
            assert!(captured.contains("\x1b[?25h"));
        }
        if mode != "output-error" {
            assert_eq!(captured.matches("latest phase").count(), 1);
            assert!(captured.find(ending) < captured.find("latest phase"));
        }
        let mut stdout = Vec::new();
        child
            .0
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing result pipe"))?
            .read_to_end(&mut stdout)?;
        assert!(String::from_utf8_lossy(&stdout).contains("{\"fixture\":true}\n"));
        assert!(!stdout.contains(&0x1b));
        assert_eq!(before, tcgetattr(&slave)?);
    }
    Ok(())
}

#[test]
#[trace("FR-048-AC-7", "FR-048-AC-12", "FR-051-AC-4")]
fn redirected_diagnostics_emit_only_plain_phase_transitions() -> io::Result<()> {
    let output = Command::new(env::current_exe()?)
        .args(["--exact", FIXTURE])
        .env(DRIVER, "pipe")
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stderr,
        b"[T+0.0s] auth: initial phase running\n[T+0.1s] auth: latest phase running\nwarning: Fixture complete.\n"
    );
    Ok(())
}

fn prompt_driver(mode: &str) -> io::Result<()> {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let terminal = super::Terminal::process(&stdout, &stderr);
    let prompt = Prompt {
        message: "Password",
        hint: None,
        kind: PromptKind::Text { masked: true },
    };
    let mut stderr = stderr.lock();
    if mode == "output-error" {
        let mut writer = FailFrameOnce {
            writer: &mut stderr,
            writes: 0,
        };
        let mut session = terminal.diagnostic_session(&mut writer, DiagnosticsFormat::Human);
        if !matches!(session.prompt(prompt), Err(error) if error.kind() == io::ErrorKind::BrokenPipe)
        {
            return Err(io::Error::other("expected the injected output failure"));
        }
    } else {
        let mut session = terminal.diagnostic_session(&mut stderr, DiagnosticsFormat::Human);
        if mode == "machine" {
            session = session.with_machine_result();
        }
        let mut progress = session.progress();
        let initial = PhaseRow {
            service: "auth",
            name: "auth",
            phase: "initial phase",
            state: PhaseState::Running,
            detail: None,
            elapsed: None,
            ready: false,
        };
        let latest = PhaseRow {
            phase: "latest phase",
            ..initial
        };
        let snapshot = PhaseSnapshot {
            title: "ix local up · auth",
            status: FrameStatus::Running,
            preflight: &[],
            rows: &[initial],
            elapsed: Duration::ZERO,
            completion: None,
        };
        progress.update(snapshot)?;
        let latest = PhaseSnapshot {
            rows: &[latest],
            elapsed: Duration::from_millis(80),
            ..snapshot
        };
        let answer = progress.prompt(prompt, latest)?;
        match (mode, answer) {
            ("submit", PromptAnswer::Text(value)) if value == "private-fixture" => {}
            ("cancel" | "interrupt" | "pipe" | "machine", PromptAnswer::Cancelled) => {}
            _ => return Err(io::Error::other("unexpected prompt answer")),
        }
        if matches!(mode, "pipe" | "machine") {
            progress.update(latest)?;
            progress.finish(latest)?;
        }
    }
    terminal
        .diagnostic_session(&mut stderr, DiagnosticsFormat::Human)
        .diagnostic(Record::warning("fixture", "Fixture complete."))?;
    crate::dispatch::write_output(&mut stdout.lock(), b"{\"fixture\":true}\n")
        .map_err(io::Error::other)?;
    Ok(())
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
