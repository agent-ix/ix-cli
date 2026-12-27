// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bounded version commands for update verification and diagnosis (FR-141, FR-143).

use std::io::{self, Read as _, Seek as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use process_wrap::std::CommandWrap;
#[cfg(windows)]
use process_wrap::std::JobObject;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;

const MAX_OUTPUT: u64 = 16 * 1024;
const POLL: Duration = Duration::from_millis(10);

/// Why a version command gave no usable output.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProbeError {
    #[error("it could not start ({0})")]
    Start(io::ErrorKind),
    #[error("it exited unsuccessfully")]
    Status,
    #[error("it did not answer in time")]
    TimedOut,
    #[error("its output could not be read")]
    Output,
}

/// Run one local version command and return its standard output.
///
/// The command starts in the program's own directory. A toolchain file in the
/// caller's project could otherwise select or install another program.
pub(crate) fn version_output(
    program: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<String, ProbeError> {
    version_output_with(program, args, limit, |_| {})
}

/// Run a version command after `prepare` has changed its environment.
pub(crate) fn version_output_with(
    program: &Path,
    args: &[&str],
    limit: Duration,
    prepare: impl FnOnce(&mut Command),
) -> Result<String, ProbeError> {
    let deadline = Instant::now() + limit;
    let mut output = tempfile::tempfile().map_err(|_| ProbeError::Output)?;
    let stdout = output.try_clone().map_err(|_| ProbeError::Output)?;
    let directory = program
        .parent()
        .ok_or(ProbeError::Start(io::ErrorKind::NotFound))?;
    let mut command = CommandWrap::with_new(program, |command| {
        command
            .args(args)
            .current_dir(directory)
            .env("RUSTUP_AUTO_INSTALL", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::null());
        prepare(command);
    });
    #[cfg(unix)]
    command.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    command.wrap(JobObject);
    let mut child = command
        .spawn()
        .map_err(|error| ProbeError::Start(error.kind()))?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            Ok(None) => break Err(ProbeError::TimedOut),
            Err(_) => break Err(ProbeError::Output),
        }
    }
    .inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    if !status.success() {
        return Err(ProbeError::Status);
    }
    let mut text = String::new();
    output
        .rewind()
        .and_then(|()| output.take(MAX_OUTPUT).read_to_string(&mut text))
        .map_err(|_| ProbeError::Output)?;
    Ok(text)
}
