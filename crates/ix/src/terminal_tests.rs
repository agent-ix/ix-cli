// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Mixed-terminal fixtures using the host's invocation composition.

use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_trace_rs::trace;
use ix_ui::{
    Completion, FrameStatus, ListingRow, PhaseRow, PhaseSnapshot, PhaseState, ProgressLog, Prompt,
    PromptAnswer, PromptKind, Record, Renderer,
};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::{Winsize, openpty};
use nix::sys::termios::{Termios, tcgetattr};

use crate::cluster::tests::SyntheticKind;
use crate::diagnostics::HostError;
use crate::dispatch::{BuiltinRoute, InvocationOutput, Providers};

const DRIVER: &str = "IX_UI_TEST_PROMPT_DRIVER";
const FIXTURE: &str = "terminal::tests::mixed_terminal_restores_progress_and_prompt";

#[test]
#[trace("FR-048-AC-10", "FR-048-AC-11", "FR-048-AC-12", "FR-051-AC-4")]
fn mixed_terminal_restores_progress_and_prompt() -> io::Result<()> {
    if let Ok(mode) = env::var(DRIVER) {
        prompt_driver(&mode);
        return Ok(());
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
        if mode == "output-error" {
            // Darwin discards unread terminal output when the last slave closes.
            read_until(
                &mut master,
                &mut transcript,
                "Could not write the IX result.",
            )?;
        }
        let status = child.0.wait()?;
        assert!(status.success(), "{mode} child status: {status}");
        assert_restored_mode(&before, &tcgetattr(&slave)?, mode);
        drop(slave);
        match master.read_to_end(&mut transcript) {
            Ok(_) => {}
            Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => {}
            Err(error) => return Err(error),
        }
        let captured = String::from_utf8_lossy(&transcript);
        assert!(captured.contains(ending), "{mode}: {captured:?}");
        assert!(!captured.contains("private-fixture"));
        if mode == "machine" {
            assert!(!captured.contains('\x1b'));
        } else {
            assert!(captured.contains("\x1b[?25h"));
        }
        assert_eq!(captured.matches("Fixture complete.").count(), 1);
        assert_eq!(
            captured.matches("Could not write the IX result.").count(),
            usize::from(mode == "output-error"),
        );
        if !matches!(mode, "output-error" | "interrupt") {
            assert_eq!(captured.matches("latest phase").count(), 1, "{captured}");
            assert!(captured.find(ending) < captured.find("latest phase"));
        }
        if mode == "interrupt" {
            assert!(captured.contains("latest phase"));
            assert!(captured.contains("1 service failed"));
        }
        let mut stdout = Vec::new();
        child
            .0
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing result pipe"))?
            .read_to_end(&mut stdout)?;
        assert_eq!(
            String::from_utf8_lossy(&stdout).contains("{\"fixture\":true}\n"),
            !matches!(mode, "interrupt" | "output-error"),
        );
        assert!(!stdout.contains(&0x1b));
    }
    Ok(())
}

fn assert_restored_mode(before: &Termios, after: &Termios, mode: &str) {
    #[cfg(not(target_os = "macos"))]
    assert_eq!(before, after, "{mode}");

    #[cfg(target_os = "macos")]
    {
        use nix::sys::termios::{LocalFlags, cfgetispeed, cfgetospeed};

        // Darwin marks pending input for kernel reprocessing during a mode switch.
        assert_eq!(
            before.local_flags - LocalFlags::PENDIN,
            after.local_flags - LocalFlags::PENDIN,
            "{mode}"
        );
        assert_eq!(before.input_flags, after.input_flags, "{mode}");
        assert_eq!(before.output_flags, after.output_flags, "{mode}");
        assert_eq!(before.control_flags, after.control_flags, "{mode}");
        assert_eq!(before.control_chars, after.control_chars, "{mode}");
        assert_eq!(cfgetispeed(before), cfgetispeed(after), "{mode}");
        assert_eq!(cfgetospeed(before), cfgetospeed(after), "{mode}");
    }
}

#[test]
#[trace("FR-048-AC-11", "FR-069-AC-5")]
fn teardown_prompt_restores_terminal_on_external_signal() -> io::Result<()> {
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
            .env(DRIVER, "teardown-signal")
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::piped())
            .stderr(Stdio::from(slave.try_clone()?))
            .spawn()?,
    );
    let mut transcript = Vec::new();
    read_until(
        &mut master,
        &mut transcript,
        "Delete kind cluster 'fixture'",
    )?;
    let signal = Command::new("/bin/kill")
        .args(["-TERM", &child.0.id().to_string()])
        .status()?;
    assert!(signal.success());
    read_until(
        &mut master,
        &mut transcript,
        "Cluster operation interrupted.",
    )?;
    assert!(child.0.wait()?.success());
    assert_restored_mode(&before, &tcgetattr(&slave)?, "teardown signal");
    Ok(())
}

#[test]
#[trace("FR-053-AC-4", "FR-069-AC-1", "FR-069-AC-2", "FR-065-AC-5")]
fn teardown_route_deletes_only_after_the_exact_name_or_bypass() -> io::Result<()> {
    const DELETE: &str = "Delete kind cluster 'fixture'";
    const NAME: &str = "Type the cluster name 'fixture'";
    for (mode, replies, deletions, ending) in [
        (
            "teardown-decline",
            &[(DELETE, "\r")][..],
            0,
            "Cancelled. Cluster not deleted.",
        ),
        (
            "teardown-escape",
            &[(DELETE, "\x1b")],
            0,
            "Cancelled. Cluster not deleted.",
        ),
        (
            "teardown-name-escape",
            &[(DELETE, "y"), (NAME, "\x1b")],
            0,
            "Cancelled. Cluster not deleted.",
        ),
        (
            "teardown-mismatch",
            &[(DELETE, "y"), (NAME, "FIXTURE\r")],
            0,
            "Name did not match 'fixture'. Cluster was not deleted.",
        ),
        (
            "teardown-exact",
            &[(DELETE, "y"), (NAME, "fixture\r")],
            1,
            "Cluster fixture deleted.",
        ),
        ("teardown-yes", &[], 1, "Cluster fixture deleted."),
    ] {
        let pair = openpty(
            Some(&Winsize {
                ws_row: 24,
                ws_col: 100,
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
                .stdout(Stdio::from(slave.try_clone()?))
                .stderr(Stdio::from(slave.try_clone()?))
                .spawn()?,
        );
        let mut transcript = Vec::new();
        for (question, reply) in replies {
            read_until(&mut master, &mut transcript, question)?;
            master.write_all(reply.as_bytes())?;
        }
        read_until(&mut master, &mut transcript, ending)?;
        read_until(
            &mut master,
            &mut transcript,
            &format!("kind deletions: {deletions}"),
        )?;
        assert!(child.0.wait()?.success(), "{mode}");
        assert_restored_mode(&before, &tcgetattr(&slave)?, mode);
        let captured = String::from_utf8_lossy(&transcript);
        assert_eq!(captured.contains(DELETE), !replies.is_empty(), "{mode}");
        assert_eq!(captured.contains(NAME), replies.len() == 2, "{mode}");
        if deletions == 1 {
            assert!(captured.contains("Cluster fixture deleted."), "{mode}");
        }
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
    let mut standalone = Vec::new();
    let mut transitions = ProgressLog::default();
    for (phase, elapsed) in [
        ("initial phase", Duration::ZERO),
        ("latest phase", Duration::from_millis(80)),
    ] {
        transitions.transition(&mut standalone, "auth", phase, PhaseState::Running, elapsed)?;
    }
    standalone.extend(
        super::Terminal::piped()
            .stdout
            .diagnostic(Record::warning("fixture", "Fixture complete."))
            .bytes(),
    );
    assert_eq!(output.stderr, standalone);
    Ok(())
}

#[test]
#[trace("FR-048-AC-1", "FR-048-AC-9")]
fn native_handler_fixture_and_standalone_listing_agree() {
    let args = ["ix", "elements", "tap", "list"].map(OsString::from);
    let terminal = super::Terminal::piped();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = crate::execute(
        &args,
        &ProgressFixture("listing"),
        &mut stdout,
        &mut stderr,
        &terminal,
    );
    assert_eq!(result, ExitCode::SUCCESS);
    assert_eq!(stdout, tap_fixture(terminal.stdout).as_bytes());
    assert!(stdout.ends_with("✧ 1 tap configured.\n".as_bytes()));
    assert_eq!(stderr, b"");
}

fn teardown_fixture(
    mode: &str,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl io::Write, impl io::Write>,
) -> Result<ExitCode, HostError> {
    if mode == "teardown-signal" {
        let executor = ix_cluster::SystemExecutor::process()?;
        crate::cluster::prompt(output, ix_cluster::Question::Delete("fixture"), &executor)?;
        return Err(HostError::InvalidInvocation(
            "Expected the teardown signal.",
        ));
    }
    let kind = SyntheticKind::default();
    let locks = tempfile::tempdir().map_err(HostError::OutputWrite)?;
    let result = kind.run(crate::cluster::Route::Down, args, output, locks.path());
    crate::dispatch::write_output(
        output.stdout,
        format!("kind deletions: {}\n", kind.deletions()).as_bytes(),
    )?;
    result
}

fn tap_fixture(renderer: Renderer) -> String {
    renderer.listing(
        "ix elements tap list",
        FrameStatus::Passed,
        &[],
        &[ListingRow::Item("github.com/agent-ix", Some("(root)"))],
        Some(Completion::Success("1 tap configured.")),
    )
}

fn prompt_driver(mode: &str) {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let terminal = super::Terminal::process(&stdout, &stderr);
    let mut args = ["ix", "local", "up", "auth"].map(OsString::from).to_vec();
    if mode == "machine" {
        args.push("--diagnostics-format=json".into());
    }
    if mode.starts_with("teardown-") {
        args = ["ix", "local", "cluster", "down"]
            .map(OsString::from)
            .to_vec();
    }
    if mode == "teardown-yes" {
        args.push("--yes".into());
    }
    let mut stderr = stderr.lock();
    let exit = if mode == "output-error" {
        let mut writer = FailFrameOnce {
            writer: &mut stderr,
            writes: 0,
        };
        crate::execute(
            &args,
            &ProgressFixture(mode),
            &mut stdout.lock(),
            &mut writer,
            &terminal,
        )
    } else {
        crate::execute(
            &args,
            &ProgressFixture(mode),
            &mut stdout.lock(),
            &mut stderr,
            &terminal,
        )
    };
    let expected = match mode {
        "output-error" => Outcome::Internal.into(),
        "interrupt" => Outcome::Invalid.into(),
        "teardown-signal" => ExitCode::from(130),
        "teardown-mismatch" => ExitCode::from(1),
        _ => ExitCode::SUCCESS,
    };
    assert_eq!(exit, expected);
}

struct ProgressFixture<'a>(&'a str);

impl Providers for ProgressFixture<'_> {
    fn builtin(
        &self,
        _route: BuiltinRoute<'_>,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl io::Write, impl io::Write>,
    ) -> Result<ExitCode, HostError> {
        let mode = self.0;
        if mode.starts_with("teardown-") {
            return teardown_fixture(mode, args, output);
        }
        if mode == "listing" {
            return crate::dispatch::write_output(
                output.stdout,
                tap_fixture(output.renderer).as_bytes(),
            );
        }
        let prompt = Prompt {
            message: "Password",
            hint: None,
            kind: PromptKind::Text { masked: true },
        };
        if mode == "output-error" {
            let Err(error) = output.terminal.prompt(prompt) else {
                return Err(HostError::InvalidInvocation(
                    "Expected the injected output failure.",
                ));
            };
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
            output
                .terminal
                .final_diagnostic(Record::error("fixture", "Fixture complete."))
                .map_err(HostError::OutputWrite)?;
            return Err(HostError::OutputWrite(error));
        }

        let mut progress = output.terminal.progress();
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
        progress.update(snapshot).map_err(HostError::OutputWrite)?;
        let latest = PhaseSnapshot {
            rows: &[latest],
            elapsed: Duration::from_millis(80),
            ..snapshot
        };
        let answer = progress
            .prompt(prompt, latest)
            .map_err(HostError::OutputWrite)?;
        match (mode, answer) {
            ("submit", PromptAnswer::Masked(value)) => {
                assert_eq!(
                    value.into_string().map_err(HostError::OutputWrite)?,
                    "private-fixture"
                );
            }
            ("cancel" | "interrupt" | "pipe" | "machine", PromptAnswer::Cancelled) => {}
            _ => return Err(HostError::InvalidInvocation("Unexpected prompt answer.")),
        }
        if mode == "interrupt" {
            let error = HostError::InvalidInvocation("1 service failed. Fixture complete.");
            error
                .with_record(|record| {
                    progress.finish(PhaseSnapshot {
                        status: FrameStatus::Failed,
                        rows: &[],
                        completion: Some(Completion::Diagnostic(record)),
                        ..latest
                    })
                })
                .map_err(HostError::OutputWrite)?;
            return Err(error);
        }
        if matches!(mode, "pipe" | "machine") {
            progress.update(latest).map_err(HostError::OutputWrite)?;
            progress.finish(latest).map_err(HostError::OutputWrite)?;
        } else {
            drop(progress);
        }
        output
            .terminal
            .diagnostic(Record::warning("fixture", "Fixture complete."))
            .map_err(HostError::OutputWrite)?;
        crate::dispatch::write_output(output.stdout, b"{\"fixture\":true}\n")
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
