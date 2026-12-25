// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bind module author commands to the host's surface, supervision and outcomes.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, ExitStatus};

use clap::ArgMatches;
use ix_authoring::{
    AuthoringError, AuthoringErrorCode, Expectation, FixtureCase, HostSurface, InspectedModule,
    ModuleKind, ReportStatus, create_module, publish_package,
};
use ix_cli_kit::Outcome;
use ix_marketplace::TargetPlatform;
use ix_marketplace::execution::{Interruption, ModuleRegistry, StructuredOutcome, Supervision};
use ix_module::protocol::{PROTOCOL_VERSION, TerminalReport};
use ix_trace_rs::implements;
use semver::Version;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, Providers, result_line, write_output};
use crate::lifecycle::write_json;
use crate::marketplace;
use crate::modules::{self, ModuleError, ModuleInvocation, ModuleSelection};
use crate::optional;
use crate::routes;

pub(crate) fn run(
    action: &str,
    args: &ArgMatches,
    providers: &impl Providers,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let host = HostSurface {
        version: Version::parse(env!("CARGO_PKG_VERSION"))
            .map_err(|_| HostError::InvalidInvocation("This IX build has no semantic version."))?,
        protocols: vec![PROTOCOL_VERSION],
        reserved_roots: routes::reserved_roots(),
        reserved_routes: optional::reserved_routes(),
    };
    match action {
        "new" => create(args, &host, output.stdout),
        "validate" => validate(args, &host, output.stdout),
        "test" => {
            let module = InspectedModule::open(path(args, "path")?, &running_platform()?, &host)?;
            test(&module, providers, output)
        }
        "package" => package(args, &host, output.stdout),
        _ => Err(HostError::UnknownCommand),
    }
}

fn path<'a>(args: &'a ArgMatches, name: &str) -> Result<&'a Path, HostError> {
    args.get_one::<PathBuf>(name)
        .map(PathBuf::as_path)
        .ok_or(HostError::InvalidInvocation("A module path is required."))
}

fn running_platform() -> Result<TargetPlatform, HostError> {
    let platform = format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH);
    Ok(TargetPlatform::try_new(&platform)?)
}

fn selected_platform(args: &ArgMatches) -> Result<TargetPlatform, HostError> {
    args.get_one::<String>("platform")
        .map_or_else(running_platform, |platform| {
            TargetPlatform::try_new(platform)
                .map_err(|_| HostError::InvalidInvocation("A platform is written as `os/arch`."))
        })
}

fn create(
    args: &ArgMatches,
    host: &HostSurface,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let id = args
        .get_one::<String>("id")
        .ok_or(HostError::InvalidInvocation("A module ID is required."))?;
    let kind = match args.get_one::<String>("kind").map(String::as_str) {
        Some("server") => ModuleKind::Server,
        _ => ModuleKind::Command,
    };
    let directory = path(args, "output-dir")?;
    let created = create_module(id, kind, directory, &running_platform()?, host)?;
    result_line(
        stdout,
        &format!("Created module {id} in {}", created.display()),
    )
}

fn validate(
    args: &ArgMatches,
    host: &HostSurface,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let module = InspectedModule::open(path(args, "path")?, &selected_platform(args)?, host)?;
    let report = module.report();
    if args.get_flag("json") {
        return write_json(&report, stdout);
    }
    let mut text = format!(
        "Valid module {} {} for {}\n",
        report.module, report.version, report.platform
    );
    for contribution in report.contributions {
        let _ = writeln!(
            text,
            "  {} {}",
            marketplace::kind_name(contribution.key.kind),
            contribution.key.name.as_str()
        );
    }
    write_output(stdout, text.as_bytes())
}

fn package(
    args: &ArgMatches,
    host: &HostSurface,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let module = InspectedModule::open(path(args, "path")?, &selected_platform(args)?, host)?;
    let report = publish_package(&module, path(args, "output-dir")?)?;
    if args.get_flag("json") {
        return write_json(&report, stdout);
    }
    result_line(
        stdout,
        &format!(
            "Packaged {} {} for {} as {} ({})",
            report.module,
            report.version,
            report.platform,
            report.package.display(),
            report.digest.as_str()
        ),
    )
}

/// Check every case, then run them in order until one does not pass.
#[implements("FR-137-AC-1", "FR-137-AC-2", "FR-137-AC-3", "FR-137-AC-4")]
fn test(
    module: &InspectedModule,
    providers: &impl Providers,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let suite = module.fixtures()?;
    let manifest = module.admitted().manifest();
    let mut registry = ModuleRegistry::new(routes::reserved_roots());
    for command in &manifest.commands {
        registry
            .register(module.admitted(), &command.root, module)
            .map_err(|error| ModuleError::new(&command.root, error))?;
    }
    let mut runs = Vec::new();
    for case in &suite.cases {
        runs.push((case, bind(case, &registry)?));
    }
    if !runs.is_empty() {
        let supervision = providers
            .supervision()
            .map_err(AuthoringError::Supervision)?;
        for (case, invocation) in runs {
            execute(case, invocation, &registry, &supervision, output)?;
            result_line(output.stdout, &format!("Passed {}", case.name))?;
        }
    }
    for server in &manifest.servers {
        result_line(
            output.stdout,
            &format!("Server {} was not started", server.name),
        )?;
    }
    result_line(
        output.stdout,
        &format!(
            "Module {} {} passed {} fixture case(s)",
            manifest.id,
            manifest.version,
            suite.cases.len()
        ),
    )
}

/// Bind a case to its route with the argument rules of an installed command.
fn bind<'a>(
    case: &'a FixtureCase,
    registry: &'a ModuleRegistry<'a>,
) -> Result<ModuleInvocation<'a>, HostError> {
    let undeclared = || case.invalid("the module declares no such command route.");
    let (root, route) = case.command.split_first().ok_or_else(undeclared)?;
    let command = registry
        .command(root)
        .map_err(|error| ModuleError::new(root, error))?
        .ok_or_else(undeclared)?;
    let args = route
        .iter()
        .chain(&case.arguments)
        .map(OsStr::new)
        .collect::<Vec<_>>();
    match modules::select(command, &args) {
        Ok(ModuleSelection::Run(invocation)) => {
            let (ModuleInvocation::Passthrough { route, .. }
            | ModuleInvocation::Structured { route, .. }) = &invocation;
            // A first argument can name a longer route of the same root.
            if route.command_path() != case.command {
                return Err(case.invalid("the arguments select another route.").into());
            }
            Ok(invocation)
        }
        Ok(ModuleSelection::Help(_)) => Err(case
            .invalid("the host answers a help request itself.")
            .into()),
        Err(_) => Err(case
            .invalid("the host refuses these arguments for the route.")
            .into()),
    }
}

fn execute(
    case: &FixtureCase,
    invocation: ModuleInvocation<'_>,
    registry: &ModuleRegistry<'_>,
    supervision: &Supervision,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<(), HostError> {
    let config = tempfile::tempdir().map_err(AuthoringError::Output)?;
    let (ModuleInvocation::Passthrough { route, .. } | ModuleInvocation::Structured { route, .. }) =
        &invocation;
    let environment = optional::environment(route, Some(config.path().as_os_str()));
    let name = case.command.join(" ");
    supervision.interrupts.limit(case.timeout());
    let outcome = match invocation {
        ModuleInvocation::Passthrough { route, args } => route
            .run_passthrough_contained(&args, environment, supervision)
            .map(|status| compare_status(case, status)),
        ModuleInvocation::Structured { route, argv } => modules::structured(
            &name,
            route,
            registry,
            argv,
            environment,
            supervision,
            output,
        )
        .map(|outcome| compare_report(case, &outcome)),
    };
    match supervision.interrupts.interruption() {
        Some(Interruption::Signal(signal)) => {
            return Err(ModuleError::cancelled(&name, signal).into());
        }
        Some(Interruption::TimeLimit) => {
            let limit = case.timeout_seconds;
            return Err(case
                .failed(format!("it ran longer than {limit} seconds."))
                .into());
        }
        None => {}
    }
    match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(case.failed(reason).into()),
        Err(error) => Err(case.failed(error.to_string()).into()),
    }
}

fn compare_status(case: &FixtureCase, status: ExitStatus) -> Result<(), String> {
    match case.expect {
        Expectation::Exit(expected) if status.code() == Some(expected.into()) => Ok(()),
        _ => Err(format!("the executable ended with {status}.")),
    }
}

fn compare_report(case: &FixtureCase, outcome: &StructuredOutcome) -> Result<(), String> {
    let StructuredOutcome::Report(report) = outcome else {
        return Err("the exchange was cancelled.".to_owned());
    };
    let status = ReportStatus::from(report);
    if case.expect == Expectation::Report(status) {
        return Ok(());
    }
    let status = status.as_str();
    Err(match report {
        TerminalReport::Ok { .. } | TerminalReport::Partial { .. } => {
            format!("the executable reported `{status}`.")
        }
        TerminalReport::Refused { message }
        | TerminalReport::Invalid { message }
        | TerminalReport::Internal { message } => {
            format!("the executable reported `{status}`: {message}")
        }
    })
}

pub(crate) fn outcome(code: AuthoringErrorCode) -> Outcome {
    match code {
        AuthoringErrorCode::Artifact(code) => crate::lifecycle::outcome(code),
        AuthoringErrorCode::Catalog(code) => marketplace::outcome(code),
        AuthoringErrorCode::FixtureInvalid | AuthoringErrorCode::FixtureMissing => Outcome::Invalid,
        AuthoringErrorCode::OutputUnavailable | AuthoringErrorCode::SupervisionUnavailable => {
            Outcome::Internal
        }
        AuthoringErrorCode::AdmissionRejected(_)
        | AuthoringErrorCode::EntrypointNotExecutable
        | AuthoringErrorCode::VersionControlPresent
        | AuthoringErrorCode::DestinationExists
        | AuthoringErrorCode::OutputInsideModule
        | AuthoringErrorCode::ReleaseConflict
        | AuthoringErrorCode::FixtureFailed => Outcome::Refused,
    }
}
