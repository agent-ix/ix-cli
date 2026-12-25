// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native entry point for the IX command-line host (FR-047).

#![forbid(unsafe_code)]

mod config;
mod diagnostics;
mod dispatch;
mod help;
mod marketplace;
mod routes;
mod secrets;
mod telemetry;
mod terminal;

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::error::ErrorKind;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::implements;

use diagnostics::HostError;
use dispatch::{InvocationOutput, Selection};
use terminal::Terminal;

const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("IX_SOURCE_SHORT"),
    ", ",
    env!("IX_SOURCE_STATE"),
    ")",
);

enum Plan<'a> {
    Dispatch(Selection<'a>),
    Parser(&'a clap::Error),
    Rejected(HostError),
}

fn main() -> ExitCode {
    let args = std::env::args_os().collect::<Vec<_>>();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let terminal = Terminal::process(&stdout, &stderr);
    execute(
        &args,
        &dispatch::BaseDistribution::new(),
        &mut stdout.lock(),
        &mut stderr.lock(),
        &terminal,
    )
}

fn execute(
    args: &[OsString],
    providers: &impl dispatch::Providers,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    terminal: &Terminal,
) -> ExitCode {
    execute_with_telemetry(
        args,
        providers,
        stdout,
        stderr,
        terminal,
        &telemetry::Telemetry::process(),
    )
}

#[implements(
    "FR-047-AC-2",
    "FR-047-AC-5",
    "FR-048-AC-5",
    "FR-048-AC-12",
    "FR-049-AC-1",
    "FR-049-AC-2",
    "FR-049-AC-6"
)]
fn execute_with_telemetry(
    args: &[OsString],
    providers: &impl dispatch::Providers,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    terminal: &Terminal,
    telemetry: &telemetry::Telemetry<'_>,
) -> ExitCode {
    let mut command = routes::command();
    let parsed = command.try_get_matches_from_mut(args);
    let plan = match &parsed {
        Ok(matches) => match dispatch::select(&command, matches) {
            Ok(selected) => Plan::Dispatch(selected),
            Err(error) => Plan::Rejected(error),
        },
        Err(error) => Plan::Parser(error),
    };
    let format = match &parsed {
        Ok(matches) => matches
            .get_one::<DiagnosticsFormat>(routes::DIAGNOSTICS_FORMAT)
            .copied(),
        Err(_) => Some(diagnostics::format_for_parse_error(args)),
    };
    let format = format.unwrap_or_else(|| {
        if matches!(
            plan,
            Plan::Rejected(HostError::UnknownCommand | HostError::RemovedClusterUp)
        ) {
            // These names have no provider that owns the remaining arguments.
            diagnostics::format_for_parse_error(args)
        } else {
            DiagnosticsFormat::default()
        }
    });
    let machine_result = match &plan {
        Plan::Dispatch(selected) => selected.machine_result(),
        Plan::Parser(_) => dispatch::machine_result_on_parse_error(args),
        Plan::Rejected(_) => false,
    };
    let observation = match &plan {
        Plan::Dispatch(selected) => selected
            .telemetry_operation()
            .and_then(|id| telemetry.start(id)),
        _ => None,
    };
    let mut diagnostics = terminal.diagnostic_session(stderr, format);
    if machine_result {
        diagnostics = diagnostics.with_machine_result();
    }
    let mut output = InvocationOutput {
        stdout,
        renderer: terminal.stdout,
        terminal: &mut diagnostics,
    };
    let result = match plan {
        Plan::Dispatch(selected) => dispatch::run(selected, providers, &mut output),
        Plan::Rejected(error) => Err(error),
        Plan::Parser(error) => match error.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                help::requested(args, output.renderer)
                    .and_then(|help| dispatch::write_output(output.stdout, help.as_bytes()))
            }
            ErrorKind::DisplayVersion => {
                dispatch::write_output(output.stdout, error.to_string().as_bytes())
            }
            ErrorKind::InvalidSubcommand => Err(HostError::UnknownCommand),
            kind => Err(HostError::invalid_invocation(kind)),
        },
    };
    let exit = match result {
        Ok(exit) => exit,
        Err(error) => {
            if error.write(output.terminal).is_err() {
                Outcome::Internal.into()
            } else {
                error.exit_code()
            }
        }
    };
    if let Some(observation) = observation {
        observation.finish(exit);
    }
    exit
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::ffi::OsString;
    use std::io::{self, Write};
    use std::path::Path;
    use std::process::ExitCode;

    use ix_cli_kit::Outcome;
    use ix_cli_kit::exit::RESERVED_COMMAND_NOT_FOUND;
    use ix_trace_rs::trace;

    use super::{Terminal, execute};
    use crate::dispatch::{OptionalRoute, Providers};

    #[derive(Default)]
    struct Resolver<'a> {
        calls: Cell<usize>,
        route: Cell<Option<OptionalRoute>>,
        path: Option<&'a Path>,
    }

    impl Providers for Resolver<'_> {
        fn entrypoint(&self, route: OptionalRoute) -> Option<&Path> {
            self.calls.set(self.calls.get() + 1);
            self.route.set(Some(route));
            self.path
        }
    }

    fn invoke(
        args: &[&str],
        resolver: &Resolver<'_>,
        stdout: &mut impl Write,
    ) -> (ExitCode, Vec<u8>) {
        let args = ["ix", "--diagnostics-format=json"]
            .into_iter()
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect::<Vec<_>>();
        let mut stderr = Vec::new();
        let status = execute(&args, resolver, stdout, &mut stderr, &Terminal::piped());
        (status, stderr)
    }

    #[trace("FR-049-AC-1", "FR-049-AC-2")]
    #[test]
    fn offline_and_rejected_requests_skip_provider_resolution() {
        let resolver = Resolver::default();
        for args in [&["--help"][..], &["version"], &["completion", "bash"]] {
            let mut output = Vec::new();
            let (exit, diagnostics) = invoke(args, &resolver, &mut output);
            assert_eq!(exit, ExitCode::SUCCESS, "{args:?}: {diagnostics:?}");
            assert!(!output.is_empty(), "{args:?}");
            assert!(diagnostics.is_empty(), "{args:?}");
        }
        for (args, expected) in [
            (
                &["local", "cluster", "unknown"][..],
                ExitCode::from(RESERVED_COMMAND_NOT_FOUND),
            ),
            (&["config", "set"][..], Outcome::Invalid.into()),
        ] {
            let mut output = Vec::new();
            let (exit, diagnostics) = invoke(args, &resolver, &mut output);
            assert_eq!(exit, expected, "{args:?}: {diagnostics:?}");
            assert!(output.is_empty(), "{args:?}");
            assert!(!diagnostics.is_empty(), "{args:?}");
        }
        assert_eq!(resolver.calls.get(), 0);
    }

    #[trace("FR-048-AC-5")]
    #[test]
    fn help_ignores_an_invalid_optional_provider_at_both_widths() {
        use ix_ui::{Capabilities, Renderer, Theme};

        for width in [40, 80] {
            let mut terminal = Terminal::piped();
            terminal.stdout = Renderer::new(
                Capabilities::new(width, false, false, false),
                Theme::Dark,
                None,
            );
            for route in [
                &["--help"][..],
                &["local", "cluster", "--help"],
                &["local", "init", "--help"],
            ] {
                let args = std::iter::once("ix")
                    .chain(route.iter().copied())
                    .map(OsString::from)
                    .collect::<Vec<_>>();
                let mut baseline = Vec::new();
                let mut present = Vec::new();
                let mut stderr = Vec::new();
                let absent = Resolver::default();
                let invalid = Resolver {
                    path: Some(Path::new("invalid-relative-provider")),
                    ..Resolver::default()
                };
                assert_eq!(
                    execute(&args, &absent, &mut baseline, &mut stderr, &terminal),
                    ExitCode::SUCCESS
                );
                assert_eq!(
                    execute(&args, &invalid, &mut present, &mut stderr, &terminal),
                    ExitCode::SUCCESS
                );
                assert_ne!(baseline, b"");
                assert_eq!(baseline, present);
                assert_eq!(
                    crate::help::requested(&args, terminal.stdout)
                        .ok()
                        .as_deref()
                        .map(str::as_bytes),
                    Some(baseline.as_slice()),
                );
                assert_eq!(stderr, b"");
                assert_eq!(absent.calls.get(), 0);
                assert_eq!(invalid.calls.get(), 0);
            }
        }
    }

    #[trace("FR-049-AC-3", "FR-049-AC-4")]
    #[test]
    fn provider_resolution_distinguishes_absence_invalid_path_and_spawn_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let executable = std::env::current_exe()?;
        let impossible_path = executable.join("ix-provider");
        for (path, outcome, kind, reason) in [
            (None, Outcome::Refused, "provider_unavailable", None),
            (
                Some(Path::new("relative-provider")),
                Outcome::Internal,
                "provider_failed",
                None,
            ),
            (
                Some(impossible_path.as_path()),
                Outcome::Internal,
                "provider_failed",
                Some("spawn"),
            ),
        ] {
            let resolver = Resolver {
                path,
                ..Resolver::default()
            };
            let mut output = Vec::new();
            let (exit, diagnostics) = invoke(&["flow"], &resolver, &mut output);
            assert_eq!(exit, outcome.into(), "{path:?}");
            assert_eq!(resolver.route.get(), Some(OptionalRoute::Flow));
            assert_eq!(resolver.calls.get(), 1);
            assert_eq!(output, b"");
            let record: serde_json::Value = serde_json::from_slice(&diagnostics)?;
            assert_eq!(
                record.get("kind").and_then(serde_json::Value::as_str),
                Some(kind)
            );
            assert_eq!(
                record.get("reason").and_then(serde_json::Value::as_str),
                reason
            );
            if path.is_none() {
                assert_eq!(
                    record.get("remedy").and_then(serde_json::Value::as_str),
                    Some("Install and enable the ix-flow provider.")
                );
            }
        }
        Ok(())
    }

    #[trace("FR-049-AC-3")]
    #[test]
    fn inactive_login_refuses_before_provider_argument_validation() -> Result<(), serde_json::Error>
    {
        for args in [&["login"][..], &["login", "--unknown-provider-flag"]] {
            let resolver = Resolver::default();
            let mut output = Vec::new();
            let (exit, diagnostics) = invoke(args, &resolver, &mut output);
            assert_eq!(exit, Outcome::Refused.into());
            assert_eq!(resolver.route.get(), Some(OptionalRoute::Login));
            assert_eq!(resolver.calls.get(), 1);
            assert_eq!(output, b"");
            let record: serde_json::Value = serde_json::from_slice(&diagnostics)?;
            assert_eq!(
                record.get("kind").and_then(serde_json::Value::as_str),
                Some("provider_unavailable")
            );
        }
        Ok(())
    }

    struct ClosedOutput;

    impl Write for ClosedOutput {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[trace("FR-049-AC-6")]
    #[test]
    fn failed_output_terminates_with_a_diagnostic() -> Result<(), serde_json::Error> {
        let resolver = Resolver::default();
        let (exit, diagnostics) = invoke(&["version"], &resolver, &mut ClosedOutput);
        assert_eq!(exit, Outcome::Internal.into());
        let record: serde_json::Value = serde_json::from_slice(&diagnostics)?;
        assert_eq!(
            record.get("kind").and_then(serde_json::Value::as_str),
            Some("output_failed")
        );
        assert_eq!(resolver.calls.get(), 0);
        Ok(())
    }
}
