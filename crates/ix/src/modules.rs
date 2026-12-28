// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bind admitted module commands to the host's parser, renderer and outcomes (FR-049).

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::process::{ExitCode, ExitStatus};
use std::time::Instant;

use clap::builder::{OsStringValueParser, PossibleValuesParser};
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, Command, ValueHint};
use ix_cli_kit::Outcome;
use ix_cli_kit::exit::caller_exit_code;
use ix_cli_kit::streams::{DiagnosticFields, Record};
use ix_marketplace::execution::{
    ExecutionError, ExecutionErrorCode, ModuleCommand, ModuleEvent, ModuleRegistry, ModuleRoute,
    StructuredOutcome, Supervision, denial_reason,
};
use ix_module::manifest::{Argument, ArgumentKind, CommandRoute, Completion, DispatchMode};
use ix_module::protocol::{BrokerFailure, DiagnosticSeverity, TerminalReport};
use ix_trace_rs::implements;
use ix_ui::{FrameStatus, PhaseRow, PhaseSnapshot, PhaseState, ProgressSession};

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, result_line};
use crate::optional;

/// A failure of one selected module route.
#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub(crate) struct ModuleError {
    route: String,
    #[source]
    failure: Failure,
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Execution(#[from] ExecutionError),
    #[error("Could not prepare to supervise the module.")]
    Supervision(#[source] io::Error),
    #[error("The module returned an unsupported exit status.")]
    Status,
    #[error("The command was cancelled.")]
    Cancelled(i32),
    #[error("{message}")]
    Report {
        kind: &'static str,
        outcome: Outcome,
        message: String,
    },
}

impl ModuleError {
    pub(crate) fn new(route: &str, error: ExecutionError) -> Self {
        Self::from_failure(route, error.into())
    }

    pub(crate) fn cancelled(route: &str, signal: i32) -> Self {
        Self::from_failure(route, Failure::Cancelled(signal))
    }

    fn from_failure(route: &str, failure: Failure) -> Self {
        Self {
            route: route.to_owned(),
            failure,
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match &self.failure {
            Failure::Execution(error) => match error.code() {
                ExecutionErrorCode::Denied(reason) => denial_reason(reason),
                ExecutionErrorCode::Withdrawn => "release_withdrawn",
                ExecutionErrorCode::Protocol(_) => "protocol_error",
                ExecutionErrorCode::InvocationTooLarge => "invalid_invocation",
                ExecutionErrorCode::Spawn | ExecutionErrorCode::Wait => "provider_failed",
                ExecutionErrorCode::RootConflict | ExecutionErrorCode::RootUndeclared => {
                    "registration_invalid"
                }
            },
            Failure::Supervision(_) | Failure::Status => "provider_failed",
            Failure::Cancelled(_) => "operation_cancelled",
            Failure::Report { kind, .. } => kind,
        }
    }

    #[implements("FR-049-AC-10", "FR-049-AC-11", "FR-049-AC-12", "FR-049-AC-13")]
    pub(crate) fn exit_code(&self) -> ExitCode {
        let outcome = match &self.failure {
            Failure::Execution(error) => match error.code() {
                ExecutionErrorCode::Denied(
                    BrokerFailure::ArtifactMismatch
                    | BrokerFailure::PublicationUncertain
                    | BrokerFailure::StateInvalid
                    | BrokerFailure::StorageUnavailable,
                ) => Outcome::Internal,
                ExecutionErrorCode::Denied(_) | ExecutionErrorCode::Withdrawn => Outcome::Refused,
                ExecutionErrorCode::InvocationTooLarge => Outcome::Invalid,
                _ => Outcome::Internal,
            },
            Failure::Supervision(_) | Failure::Status => Outcome::Internal,
            Failure::Cancelled(signal) => {
                return signal_status(*signal).unwrap_or(Outcome::Internal.into());
            }
            Failure::Report { outcome, .. } => *outcome,
        };
        outcome.into()
    }

    #[implements("FR-133-AC-6")]
    pub(crate) fn with_record<T>(&self, write: impl FnOnce(Record<'_>) -> T) -> T {
        let reason = match &self.failure {
            Failure::Execution(ExecutionError::Protocol { source, .. }) => {
                Some(source.code().as_str())
            }
            Failure::Execution(ExecutionError::Spawn(_)) => Some("spawn"),
            Failure::Execution(ExecutionError::Wait(_)) => Some("wait"),
            _ => None,
        };
        // Repair recovers this state or reports its exact cause.
        let remedy = matches!(
            &self.failure,
            Failure::Execution(ExecutionError::Denied(
                BrokerFailure::PublicationUncertain | BrokerFailure::StateInvalid
            ))
        )
        .then_some("Run ix modules repair for the affected scope.");
        write(
            Record::error(self.kind(), &self.to_string()).with_fields(DiagnosticFields {
                subject: Some(&self.route),
                reason,
                remedy,
                ..DiagnosticFields::default()
            }),
        )
    }
}

/// A module route with arguments that passed the admitted declarations.
pub(crate) enum ModuleInvocation<'a> {
    Passthrough {
        route: ModuleRoute<'a>,
        args: Vec<&'a OsStr>,
    },
    Structured {
        route: ModuleRoute<'a>,
        argv: Vec<String>,
    },
}

pub(crate) enum ModuleSelection<'a> {
    Help(Box<Command>),
    Run(ModuleInvocation<'a>),
}

/// Select a route from static metadata. This starts no process.
#[implements("FR-049-AC-2", "FR-049-AC-8", "FR-049-AC-15")]
pub(crate) fn select<'a>(
    command: ModuleCommand<'a>,
    args: &[&'a OsStr],
) -> Result<ModuleSelection<'a>, HostError> {
    let Some((route, rest)) = command.select(args) else {
        return group_help(command, args).map(|help| ModuleSelection::Help(Box::new(help)));
    };
    let metadata = route.metadata();
    let help = leaf(metadata, &route.command_path());
    // A passthrough route without declarations only reserves the two exact help tokens.
    // Clap can parse the first character of a native flag as grouped `-h` before it
    // notices that the rest of that argument belongs to the executable.
    if route.mode() == DispatchMode::Passthrough && metadata.arguments.is_empty() {
        if matches!(
            rest.first().and_then(|arg| arg.to_str()),
            Some("-h" | "--help")
        ) {
            return Ok(ModuleSelection::Help(Box::new(help)));
        }
        return Ok(ModuleSelection::Run(ModuleInvocation::Passthrough {
            route,
            args: rest.to_vec(),
        }));
    }
    let parsed = validator(metadata)
        .try_get_matches_from(rest)
        .map_err(|error| error.kind());
    let invocation = match (route.mode(), parsed) {
        (_, Err(ErrorKind::DisplayHelp)) => return Ok(ModuleSelection::Help(Box::new(help))),
        // The executable owns every argument from the first undeclared one.
        (DispatchMode::Passthrough, Ok(_) | Err(ErrorKind::UnknownArgument)) => {
            ModuleInvocation::Passthrough {
                route,
                args: rest.to_vec(),
            }
        }
        (DispatchMode::Structured, Ok(_)) => ModuleInvocation::Structured {
            route,
            argv: rest
                .iter()
                .map(|arg| arg.to_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(|| HostError::invalid_invocation(ErrorKind::InvalidUtf8))?,
        },
        (_, Err(kind)) => return Err(HostError::invalid_invocation(kind)),
    };
    Ok(ModuleSelection::Run(invocation))
}

fn group_help(command: ModuleCommand<'_>, args: &[&OsStr]) -> Result<Command, HostError> {
    let tree = definition(command);
    let mut selected = &tree;
    for arg in args {
        if *arg == "--help" || *arg == "-h" {
            break;
        }
        if arg.as_encoded_bytes().starts_with(b"-") {
            return Err(HostError::invalid_invocation(ErrorKind::UnknownArgument));
        }
        selected = selected
            .find_subcommand(arg)
            .ok_or(HostError::UnknownCommand)?;
    }
    Ok(selected.clone())
}

/// Add active module commands to the host's tree for help and completion.
#[implements("FR-049-AC-8", "FR-050-AC-2", "FR-052-AC-4")]
pub(crate) fn extend(mut root: Command, registry: &ModuleRegistry<'_>) -> Command {
    let mut commands = registry.commands().peekable();
    if commands.peek().is_some() {
        // Host options are parsed before a module root. Building first keeps them
        // out of the module's own options.
        root.build();
    }
    commands.fold(root, |root, command| root.subcommand(definition(command)))
}

/// Make every admitted text inert in a script that the user's shell evaluates.
///
/// The generators place completion values where a shell expands them, and the Bash
/// result then reaches the command line unquoted. No quoting survives all of those
/// steps, so values that need any are left out.
#[implements("FR-049-AC-16")]
pub(crate) fn inert(command: Command) -> Command {
    let command = match command.get_about().map(ToString::to_string) {
        Some(about) => command.about(quotable(&about)),
        None => command,
    };
    command
        .mut_args(|arg| {
            let values = arg.get_possible_values();
            let kept = values
                .iter()
                .filter(|value| value.get_name().bytes().all(is_inert))
                .cloned()
                .collect::<Vec<_>>();
            let help = arg.get_help().map(|help| quotable(&help.to_string()));
            let arg = match help {
                Some(help) => arg.help(help),
                None => arg,
            };
            if kept.len() == values.len() {
                arg
            } else if kept.is_empty() {
                arg.value_parser(OsStringValueParser::new())
                    .value_hint(ValueHint::Other)
            } else {
                arg.value_parser(PossibleValuesParser::new(kept))
            }
        })
        .mut_subcommands(inert)
}

fn is_inert(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"_-./:@+,".contains(&byte)
}

/// Spell every quotation mark that PowerShell accepts as the one that all the
/// generators escape.
fn quotable(help: &str) -> String {
    help.replace(['\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'], "'")
}

fn definition(command: ModuleCommand<'_>) -> Command {
    let contribution = command.contribution();
    let routes = contribution.routes.iter().collect::<Vec<_>>();
    let about = format!("Run commands from {}", command.module_id());
    node(std::slice::from_ref(&contribution.root), &routes, &about)
}

fn node(path: &[String], routes: &[&CommandRoute], about: &str) -> Command {
    let depth = path.len() - 1;
    if let [route] = routes
        && route.path.len() == depth
    {
        return leaf(route, path);
    }
    let mut group = named(path)
        .about(about.to_owned())
        .disable_help_subcommand(true);
    let mut names = Vec::new();
    for name in routes.iter().filter_map(|route| route.path.get(depth)) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    for name in names {
        let children = routes
            .iter()
            .copied()
            .filter(|route| route.path.get(depth) == Some(name))
            .collect::<Vec<_>>();
        let mut child = path.to_vec();
        child.push(name.clone());
        group = group.subcommand(node(&child, &children, about));
    }
    group
}

fn named(path: &[String]) -> Command {
    let name = path.last().cloned().unwrap_or_default();
    Command::new(name)
        .bin_name(format!("ix {}", path.join(" ")))
        .disable_version_flag(true)
}

/// Define a route for help and completion.
fn leaf(route: &CommandRoute, path: &[String]) -> Command {
    let command = named(path).about(route.help.clone());
    route
        .arguments
        .iter()
        .fold(with_help(command, &route.arguments), |command, argument| {
            let arg = arg(argument);
            command.arg(match &argument.completion {
                Some(Completion::File {}) => arg.value_hint(ValueHint::FilePath),
                Some(Completion::Directory {}) => arg.value_hint(ValueHint::DirPath),
                Some(Completion::Values { values }) => {
                    arg.value_parser(PossibleValuesParser::new(values.clone()))
                }
                None => arg,
            })
        })
}

/// Define a route's declared validation. Completion values remain suggestions.
fn validator(route: &CommandRoute) -> Command {
    let command = Command::new("module")
        .no_binary_name(true)
        .disable_version_flag(true);
    with_help(command, &route.arguments).args(route.arguments.iter().map(arg))
}

/// Keep the host's help spellings unless the manifest declares them.
fn with_help(command: Command, arguments: &[Argument]) -> Command {
    let command = command.disable_help_flag(true);
    if arguments
        .iter()
        .any(|argument| argument.name == "help" && argument.kind != ArgumentKind::Positional)
    {
        return command;
    }
    // Declared names never contain a space.
    let help = Arg::new("host help")
        .long("help")
        .action(ArgAction::Help)
        .help("Show this help");
    let short = arguments
        .iter()
        .any(|argument| argument.short.as_deref() == Some("h"));
    command.arg(if short { help } else { help.short('h') })
}

fn arg(argument: &Argument) -> Arg {
    let action = if argument.repeatable {
        ArgAction::Append
    } else {
        ArgAction::Set
    };
    let arg = Arg::new(argument.name.clone())
        .help(argument.help.clone())
        .required(argument.required)
        .value_parser(OsStringValueParser::new())
        .action(action);
    let label = argument.name.to_ascii_uppercase();
    let arg = match argument.kind {
        ArgumentKind::Positional => {
            let arg = arg.value_name(label).allow_negative_numbers(true);
            return if argument.repeatable {
                arg.num_args(1..)
            } else {
                arg
            };
        }
        ArgumentKind::Option => arg.value_name(label).allow_negative_numbers(true),
        // A valueless option can be required and rejects an undeclared repetition.
        ArgumentKind::Flag => arg.num_args(0).default_missing_value("true"),
    };
    let arg = arg.long(argument.name.clone());
    match argument
        .short
        .as_deref()
        .and_then(|short| short.chars().next())
    {
        Some(short) => arg.short(short),
        None => arg,
    }
}

/// Run a selected route and map its result to the host's outcome.
#[implements(
    "FR-047-AC-8",
    "FR-049-AC-4",
    "FR-049-AC-5",
    "FR-049-AC-10",
    "FR-049-AC-11",
    "FR-049-AC-12"
)]
pub(crate) fn run(
    invocation: ModuleInvocation<'_>,
    registry: &ModuleRegistry<'_>,
    supervision: io::Result<&Supervision>,
    config_root: Option<&OsStr>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let (ModuleInvocation::Passthrough { route, .. } | ModuleInvocation::Structured { route, .. }) =
        &invocation;
    let name = route.command_path().join(" ");
    let fail = |failure: Failure| HostError::from(ModuleError::from_failure(&name, failure));
    if let Some(record) = route.withdrawal() {
        let message = record.to_string();
        if record.status == ix_marketplace::WithdrawalStatus::Blocked {
            return Err(fail(report("release_withdrawn", Outcome::Refused, message)));
        }
        let _ = output
            .terminal
            .diagnostic(Record::warning("release_withdrawn", &message));
    }
    let supervision = supervision.map_err(|error| fail(Failure::Supervision(error)))?;
    let mut environment = optional::environment(route, config_root);
    // Quire can start this program until it exits.
    let _quoin = optional::supply_quoin(route, registry, &mut environment);
    match invocation {
        ModuleInvocation::Passthrough { route, args } => {
            let status = route
                .run_passthrough(&args, environment, supervision)
                .map_err(|error| fail(error.into()))?;
            child_status(status).ok_or_else(|| fail(Failure::Status))
        }
        ModuleInvocation::Structured { route, argv } => {
            let outcome = structured(
                &name,
                route,
                registry,
                argv,
                environment,
                supervision,
                output,
            )
            .map_err(|error| fail(error.into()))?;
            let terminal = match outcome {
                StructuredOutcome::Report(terminal) => terminal,
                StructuredOutcome::Cancelled(signal) => {
                    return Err(fail(Failure::Cancelled(signal)));
                }
            };
            let exit = ix_telemetry::report_outcome(&terminal);
            let payload = match terminal {
                TerminalReport::Ok { payload } | TerminalReport::Partial { payload } => payload,
                TerminalReport::Refused { message } => {
                    return Err(fail(report("module_refused", exit, message)));
                }
                TerminalReport::Invalid { message } => {
                    return Err(fail(report("module_invalid", exit, message)));
                }
                TerminalReport::Internal { message } => {
                    return Err(fail(report("module_failed", exit, message)));
                }
            };
            result_line(output.stdout, payload.as_str())?;
            Ok(exit.into())
        }
    }
}

fn report(kind: &'static str, outcome: Outcome, message: String) -> Failure {
    Failure::Report {
        kind,
        outcome,
        message,
    }
}

pub(crate) fn structured(
    name: &str,
    route: ModuleRoute<'_>,
    registry: &ModuleRegistry<'_>,
    argv: Vec<String>,
    environment: Vec<(OsString, OsString)>,
    supervision: &Supervision,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<StructuredOutcome, ExecutionError> {
    let mut display = Display {
        name,
        started: Instant::now(),
        session: output.terminal.progress(),
        message: None,
        drawn: Instant::now(),
    };
    let result = route.run_structured(registry, argv, environment, supervision, &mut |event| {
        // A closed diagnostic stream does not change the command's outcome.
        let _ = display.show(&event);
    });
    let (status, state) = match &result {
        Ok(StructuredOutcome::Report(
            TerminalReport::Ok { .. } | TerminalReport::Partial { .. },
        )) => (FrameStatus::Passed, PhaseState::Done),
        Ok(StructuredOutcome::Cancelled(_)) => (FrameStatus::Failed, PhaseState::Cancelled),
        _ => (FrameStatus::Failed, PhaseState::Failed),
    };
    let _ = display.finish(status, state);
    result
}

/// The invocation's single progress view and its interleaved diagnostics.
struct Display<'a, 'writer, W: Write> {
    name: &'a str,
    started: Instant,
    session: ProgressSession<'writer, W>,
    message: Option<String>,
    drawn: Instant,
}

/// Refresh interval of a live view (FR-048).
const REFRESH: std::time::Duration = std::time::Duration::from_millis(80);

impl<W: Write> Display<'_, '_, W> {
    #[implements("FR-049-AC-10", "FR-049-AC-11")]
    fn show(&mut self, event: &ModuleEvent) -> io::Result<()> {
        match event {
            ModuleEvent::Progress(progress) => self.progress(&progress.message),
            ModuleEvent::Diagnostic(diagnostic) => match diagnostic.severity {
                DiagnosticSeverity::Info => self.progress(&diagnostic.message),
                DiagnosticSeverity::Warning => {
                    self.diagnostic(Record::warning("module_warning", &diagnostic.message), None)
                }
                DiagnosticSeverity::Error => {
                    self.diagnostic(Record::error("module_error", &diagnostic.message), None)
                }
            },
            ModuleEvent::Stderr { text, truncated } => {
                for line in text.lines().filter(|line| !line.is_empty()) {
                    self.diagnostic(Record::warning("module_stderr", line), None)?;
                }
                if *truncated {
                    self.diagnostic(
                        Record::warning("module_stderr", "Further stderr output was discarded."),
                        Some("truncated"),
                    )?;
                }
                Ok(())
            }
            ModuleEvent::Idle if self.drawn.elapsed() >= REFRESH => self.draw(),
            ModuleEvent::Idle => Ok(()),
        }
    }

    fn progress(&mut self, message: &str) -> io::Result<()> {
        self.message = Some(message.to_owned());
        self.draw()
    }

    fn diagnostic(&mut self, record: Record<'_>, reason: Option<&str>) -> io::Result<()> {
        self.session
            .diagnostic(record.with_fields(DiagnosticFields {
                subject: Some(self.name),
                reason,
                ..DiagnosticFields::default()
            }))?;
        self.draw()
    }

    fn draw(&mut self) -> io::Result<()> {
        let Some(message) = &self.message else {
            return Ok(());
        };
        self.drawn = Instant::now();
        let elapsed = self.started.elapsed();
        self.session.update(PhaseSnapshot {
            title: self.name,
            status: FrameStatus::Running,
            preflight: &[],
            rows: &[phase(self.name, message, PhaseState::Running, elapsed)],
            elapsed,
            completion: None,
        })
    }

    fn finish(self, status: FrameStatus, state: PhaseState) -> io::Result<()> {
        let Some(message) = &self.message else {
            return Ok(());
        };
        let elapsed = self.started.elapsed();
        self.session.finish(PhaseSnapshot {
            title: self.name,
            status,
            preflight: &[],
            rows: &[phase(self.name, message, state, elapsed)],
            elapsed,
            completion: None,
        })
    }
}

fn phase<'a>(
    name: &'a str,
    message: &'a str,
    state: PhaseState,
    elapsed: std::time::Duration,
) -> PhaseRow<'a> {
    PhaseRow {
        service: name,
        name,
        phase: message,
        state,
        detail: None,
        elapsed: Some(elapsed),
        ready: matches!(state, PhaseState::Done),
    }
}

#[implements("FR-047-AC-8", "FR-049-AC-5")]
fn child_status(status: ExitStatus) -> Option<ExitCode> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return signal_status(signal);
        }
    }
    let code = u8::try_from(status.code()?).ok()?;
    caller_exit_code(code).ok()
}

fn signal_status(signal: i32) -> Option<ExitCode> {
    let code = u8::try_from(signal.checked_add(128)?).ok()?;
    Some(ExitCode::from(code))
}
