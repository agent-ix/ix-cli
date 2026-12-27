// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native entry point for the IX command-line host (FR-047).

#![forbid(unsafe_code)]

mod authoring;
mod authority;
mod cluster;
mod config;
mod deployment;
mod diagnostics;
mod dispatch;
mod doctor;
mod elements;
mod ephemeral;
mod events;
mod help;
mod identity;
mod installed;
mod lifecycle;
mod marketplace;
mod module_lock;
#[cfg(all(test, unix))]
mod module_tests;
mod module_updates;
mod modules;
mod optional;
mod probe;
mod routes;
mod secrets;
mod takeover;
mod telemetry;
mod terminal;
mod tunnel;
mod update;

use std::cell::{LazyCell, OnceCell};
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
        &dispatch::BaseDistribution::new(&args),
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
    "FR-049-AC-6",
    "FR-204-AC-4"
)]
fn execute_with_telemetry(
    args: &[OsString],
    providers: &impl dispatch::Providers,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    terminal: &Terminal,
    telemetry: &telemetry::Telemetry<'_>,
) -> ExitCode {
    // Only help, completion and roots outside the built-in tree read the registry.
    let modules = LazyCell::new(|| providers.modules());
    // Dropped after the last write, so that a signal can end a blocked host.
    let supervision = OnceCell::new();
    let mut command = routes::command();
    let parsed = command.try_get_matches_from_mut(args);
    let plan = match &parsed {
        Ok(matches) => match dispatch::select(&command, matches, || &*modules) {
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
    let configured = match (&plan, &parsed) {
        (Plan::Dispatch(selected), Ok(args))
            if !machine_result && selected.uses_configured_theme() =>
        {
            terminal.configured_theme(args)
        }
        _ => None,
    };
    let terminal = configured.as_ref().unwrap_or(terminal);
    let settings = match &plan {
        Plan::Dispatch(selected) => selected.settings_report(terminal.stderr_is_tty),
        _ => None,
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
        command_failed: false,
    };
    let result = match plan {
        Plan::Dispatch(selected) => {
            if let Some(args) = selected.cluster_settings() {
                providers.ignored_settings(args, &mut output);
            }
            dispatch::run(selected, providers, || &*modules, &supervision, &mut output)
        }
        Plan::Rejected(error) => Err(error),
        Plan::Parser(error) => match error.kind() {
            ErrorKind::DisplayHelp
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            // `ix help <root>` can name a module that the built-in parser does not know.
            | ErrorKind::InvalidSubcommand => {
                help::requested(args, output.renderer, &modules)
                    .and_then(|help| dispatch::write_output(output.stdout, help.as_bytes()))
            }
            ErrorKind::DisplayVersion => {
                dispatch::write_output(output.stdout, error.to_string().as_bytes())
            }
            kind => Err(HostError::invalid_invocation(kind)),
        },
    };
    let command_failed = output.command_failed;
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
    if let Some(args) = settings {
        providers.unconfirmed_settings(args, &mut output);
    }
    if let Some(observation) = observation.filter(|_| !command_failed) {
        observation.finish(exit);
    }
    exit
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::ffi::OsString;
    use std::io::{self, Write};
    use std::process::ExitCode;

    use ix_cli_kit::Outcome;
    use ix_cli_kit::exit::RESERVED_COMMAND_NOT_FOUND;
    use ix_marketplace::execution::ModuleRegistry;
    use ix_module::protocol::BrokerFailure;
    use ix_trace_rs::trace;

    use super::{Terminal, execute};
    use crate::dispatch::Providers;
    use crate::routes;

    /// Counts reads of an empty installation set.
    #[derive(Default)]
    struct Resolver {
        reads: Cell<usize>,
    }

    impl Providers for Resolver {
        fn modules(&self) -> ModuleRegistry<'_> {
            self.reads.set(self.reads.get() + 1);
            ModuleRegistry::new(routes::reserved_roots())
        }
    }

    fn invoke(args: &[&str], resolver: &Resolver, stdout: &mut impl Write) -> (ExitCode, Vec<u8>) {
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
    fn only_help_and_completion_read_static_module_metadata() {
        let resolver = Resolver::default();
        for (args, reads) in [
            (&["version"][..], 0),
            (&["--help"], 1),
            (&["completion", "bash"], 2),
        ] {
            let mut output = Vec::new();
            let (exit, diagnostics) = invoke(args, &resolver, &mut output);
            assert_eq!(exit, ExitCode::SUCCESS, "{args:?}: {diagnostics:?}");
            assert!(!output.is_empty(), "{args:?}");
            assert!(diagnostics.is_empty(), "{args:?}");
            assert_eq!(resolver.reads.get(), reads, "{args:?}");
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
        assert_eq!(resolver.reads.get(), 2);
    }

    /// Supplies an installation set in which `flow` cannot run.
    struct Ineligible;

    impl Providers for Ineligible {
        fn modules(&self) -> ModuleRegistry<'_> {
            let mut registry = ModuleRegistry::new(routes::reserved_roots());
            assert!(
                registry
                    .register_ineligible("flow", BrokerFailure::TrustDenied)
                    .is_ok()
            );
            registry
        }
    }

    #[trace("FR-048-AC-5", "FR-049-AC-8")]
    #[test]
    fn help_omits_an_ineligible_module_at_both_widths() {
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
                assert_eq!(
                    execute(
                        &args,
                        &Resolver::default(),
                        &mut baseline,
                        &mut stderr,
                        &terminal
                    ),
                    ExitCode::SUCCESS
                );
                assert_eq!(
                    execute(&args, &Ineligible, &mut present, &mut stderr, &terminal),
                    ExitCode::SUCCESS
                );
                assert_ne!(baseline, b"");
                assert_eq!(baseline, present);
                assert_eq!(stderr, b"");
            }
        }
    }

    #[trace("FR-049-AC-3")]
    #[test]
    fn inactive_reservations_refuse_before_argument_validation() -> Result<(), serde_json::Error> {
        for (args, remedy) in [
            (&["login"][..], "ix install agent-ix/auth"),
            (
                &["login", "--unknown-provider-flag"],
                "ix install agent-ix/auth",
            ),
            (&["flow"], "ix install agent-ix/flow"),
        ] {
            let resolver = Resolver::default();
            let mut output = Vec::new();
            let (exit, diagnostics) = invoke(args, &resolver, &mut output);
            assert_eq!(exit, Outcome::Refused.into());
            assert_eq!(resolver.reads.get(), 1);
            assert_eq!(output, b"");
            let record: serde_json::Value = serde_json::from_slice(&diagnostics)?;
            for (field, expected) in [("kind", "provider_unavailable"), ("remedy", remedy)] {
                assert_eq!(
                    record.get(field).and_then(serde_json::Value::as_str),
                    Some(expected)
                );
            }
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
        assert_eq!(resolver.reads.get(), 0);
        Ok(())
    }
}
