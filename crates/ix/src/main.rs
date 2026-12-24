// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native entry point for the IX command-line host (FR-047).

#![forbid(unsafe_code)]

mod diagnostics;
mod dispatch;
mod routes;

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::error::ErrorKind;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::{ColorChoice, ColorDecision, Diagnostics, DiagnosticsFormat};
use ix_trace_rs::implements;

use diagnostics::HostError;

const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("IX_SOURCE_SHORT"),
    ", ",
    env!("IX_SOURCE_STATE"),
    ")",
);

fn main() -> ExitCode {
    execute(
        std::env::args_os().collect(),
        &dispatch::BaseDistribution,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
        ColorChoice::Auto.resolve(),
    )
}

#[implements("FR-047-AC-2", "FR-047-AC-5")]
fn execute(
    args: Vec<OsString>,
    providers: &impl dispatch::Executables,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    color: ColorDecision,
) -> ExitCode {
    let mut command = routes::command();
    let parsed = command.try_get_matches_from_mut(&args);
    let format = match &parsed {
        Ok(matches) => matches
            .get_one::<DiagnosticsFormat>(routes::DIAGNOSTICS_FORMAT)
            .copied()
            .unwrap_or_default(),
        Err(_) => diagnostics::format_for_parse_error(&args),
    };
    let result = match parsed {
        Ok(matches) => dispatch::run(&command, &matches, providers, stdout),
        Err(error) => match error.kind() {
            ErrorKind::DisplayHelp
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            | ErrorKind::DisplayVersion => {
                dispatch::write_output(stdout, error.to_string().as_bytes())
            }
            ErrorKind::InvalidSubcommand => Err(HostError::UnknownCommand),
            kind => Err(HostError::invalid_invocation(kind)),
        },
    };
    match result {
        Ok(exit) => exit,
        Err(error) => {
            if error
                .write(Diagnostics::new(format, color), stderr)
                .is_err()
            {
                return Outcome::Internal.into();
            }
            error.exit_code()
        }
    }
}
