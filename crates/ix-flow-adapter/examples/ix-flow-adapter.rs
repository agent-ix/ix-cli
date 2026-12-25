// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Entrypoint of `ix flow`, which becomes the operator's `ix-flow` (FR-173).

#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Write as _};
use std::process::{Command, ExitCode};

use ix_cli_kit::Outcome;
use ix_programs::find_program;
use ix_trace_rs::implements;
use ix_ui::{DiagnosticFields, Record, Renderer};

const PROGRAM: &str = "ix-flow";

#[implements("FR-173-AC-1", "FR-173-AC-2", "FR-173-AC-4")]
fn main() -> ExitCode {
    let Some(program) = env::var_os("PATH").and_then(|path| find_program(PROGRAM, &path)) else {
        report(
            "provider_unavailable",
            "`ix-flow` is not in an absolute PATH directory.",
            Some("Install ix-flow and add its directory to PATH."),
        );
        return Outcome::Refused.into();
    };
    match run(Command::new(program).args(env::args_os().skip(1))) {
        Ok(status) => status,
        Err(error) => {
            let message = format!("Could not start `ix-flow`: {}.", error.kind());
            report("provider_failed", &message, None);
            Outcome::Internal.into()
        }
    }
}

/// Replace this process, so `ix-flow` owns the signals and the exit status.
#[cfg(unix)]
fn run(command: &mut Command) -> io::Result<ExitCode> {
    use std::os::unix::process::CommandExt as _;

    Err(command.exec())
}

#[cfg(not(unix))]
fn run(command: &mut Command) -> io::Result<ExitCode> {
    let code = command.status()?.code();
    Ok(code
        .and_then(|code| u8::try_from(code).ok())
        .map_or(Outcome::Internal.into(), ExitCode::from))
}

fn report(kind: &str, message: &str, remedy: Option<&str>) {
    let stderr = io::stderr();
    // The human form shows only the message.
    let message = format!("{kind}: {message}");
    let text = Renderer::process_stderr(&stderr).diagnostic(
        Record::error(kind, &message).with_fields(DiagnosticFields {
            subject: Some("flow"),
            remedy,
            ..DiagnosticFields::default()
        }),
    );
    // A closed stderr leaves only the status to report.
    let _ = stderr.lock().write_all(text.as_bytes());
}
