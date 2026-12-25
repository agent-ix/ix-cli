// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Dispatch parsed routes and preserve executable provider outcomes (FR-047).

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::Path;
use std::process::{Command as ProcessCommand, ExitCode, ExitStatus};

use clap::{ArgMatches, Command};
use clap_complete::Shell;
use ix_cli_kit::Outcome;
use ix_cli_kit::exit::caller_exit_code;
use ix_cli_kit::streams::write_result;
use ix_trace_rs::implements;
use ix_ui::{Renderer, TerminalSession};
use serde::Serialize;

use crate::LONG_VERSION;
use crate::cluster::{self, Route as ClusterRoute};
use crate::diagnostics::HostError;
use crate::marketplace;
use crate::routes::{self, ALIASES};

pub(crate) struct InvocationOutput<'a, 'writer, W: Write, E: Write> {
    pub(crate) stdout: &'a mut W,
    pub(crate) renderer: Renderer,
    pub(crate) terminal: &'a mut TerminalSession<'writer, E>,
}

pub(crate) trait Providers {
    /// Run the selected built-in handler with its validated arguments.
    fn builtin(
        &self,
        route: BuiltinRoute<'_>,
        _args: &ArgMatches,
        _output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        Err(HostError::BuiltinUnavailable(route.0.join(" ")))
    }

    /// Resolve a reserved route against the active, verified installation set.
    fn entrypoint(&self, route: OptionalRoute) -> Option<&Path>;
}

pub(crate) struct BaseDistribution {
    catalog_fetcher: fn() -> ix_marketplace::NativeFetcher<'static>,
}

impl BaseDistribution {
    pub(crate) const fn new() -> Self {
        Self {
            catalog_fetcher: ix_marketplace::NativeFetcher::new,
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) const fn with_catalog_fixture(
        catalog_fetcher: fn() -> ix_marketplace::NativeFetcher<'static>,
    ) -> Self {
        Self { catalog_fetcher }
    }
}

impl Providers for BaseDistribution {
    #[implements(
        "FR-072-AC-4",
        "FR-073-AC-5",
        "FR-074-AC-3",
        "FR-077-AC-1",
        "FR-077-AC-2",
        "FR-077-AC-3"
    )]
    fn builtin(
        &self,
        route: BuiltinRoute<'_>,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        match route.0.as_slice() {
            ["config", action] => crate::config::run(action, args, output),
            ["local", "init"] => cluster::init(args),
            ["local", "up"] => crate::deployment::run(args, output),
            ["local", "status"] | ["local", "cluster", "status"] => {
                cluster::run(ClusterRoute::Status, args, output)
            }
            ["local", "cluster", "start"] => cluster::run(ClusterRoute::Start, args, output),
            ["local", "cluster", "stop"] => cluster::run(ClusterRoute::Stop, args, output),
            ["local", "cluster", "down"] => cluster::run(ClusterRoute::Down, args, output),
            ["local", "cluster", "refresh-cert"] => {
                cluster::run(ClusterRoute::Refresh, args, output)
            }
            ["secrets", action] => crate::secrets::run(action, args, output),
            ["secrets", "age", "import"] => crate::secrets::import(args, output),
            ["modules" | "install" | "link" | "rollback" | "uninstall"] | ["modules", "repair"] => {
                crate::lifecycle::run(&route.0, args, output)
            }
            path => {
                let selected = marketplace::Route::from_path(path)
                    .ok_or_else(|| HostError::BuiltinUnavailable(path.join(" ")))?;
                marketplace::Invocation::bind(selected, args)?.run(self.catalog_fetcher, output)
            }
        }
    }

    fn entrypoint(&self, _route: OptionalRoute) -> Option<&Path> {
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OptionalRoute {
    Login,
    Logout,
    Whoami,
    Flow,
}

impl OptionalRoute {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "login" => Some(Self::Login),
            "logout" => Some(Self::Logout),
            "whoami" => Some(Self::Whoami),
            "flow" => Some(Self::Flow),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Logout => "logout",
            Self::Whoami => "whoami",
            Self::Flow => "flow",
        }
    }

    fn activation(self) -> &'static str {
        match self {
            Self::Login | Self::Logout | Self::Whoami => "Enable the IX service login provider.",
            Self::Flow => "Install and enable the ix-flow provider.",
        }
    }
}

enum Operation<'a> {
    Help(&'a Command),
    Version(VersionFormat),
    Completion(Shell),
    Update(UpdateMode),
    Builtin(BuiltinInvocation<'a>),
    Executable(ExecutableInvocation<'a>),
}

#[derive(Clone, Copy)]
enum VersionFormat {
    Text,
    Json,
}

impl VersionFormat {
    fn selected(args: &ArgMatches) -> Self {
        if args.get_flag("json") {
            Self::Json
        } else {
            Self::Text
        }
    }
}

pub(crate) struct Selection<'a>(Operation<'a>);

impl Selection<'_> {
    pub(crate) fn machine_result(&self) -> bool {
        match &self.0 {
            Operation::Version(VersionFormat::Json) => true,
            Operation::Builtin(invocation) => {
                marketplace::Route::from_path(&invocation.route.0)
                    .is_some_and(|route| route.machine_result(invocation.args))
                    || (matches!(invocation.route.0.as_slice(), ["local", "up"])
                        || crate::lifecycle::selected(&invocation.route.0))
                        && invocation.args.get_flag("json")
            }
            _ => false,
        }
    }
}

#[implements("FR-048-AC-7")]
pub(crate) fn machine_result_on_parse_error(args: &[OsString]) -> bool {
    let mut args = args.iter().skip(1);
    let supports_json = match route_token(&mut args) {
        Some(
            "version" | "search" | "up" | "modules" | "install" | "link" | "rollback" | "uninstall",
        ) => true,
        Some("local") => matches!(route_token(&mut args), Some("up")),
        Some("marketplace") => {
            matches!(route_token(&mut args), Some("list" | "search" | "refresh"))
        }
        _ => false,
    };
    supports_json
        && args
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--json")
}

fn route_token<'a>(args: &mut impl Iterator<Item = &'a OsString>) -> Option<&'a str> {
    while let Some(arg) = args.next() {
        match arg.to_str()? {
            "--" => return None,
            "--config-root" | "--diagnostics-format" => {
                args.next();
            }
            value if value.starts_with('-') => {}
            value => return Some(value),
        }
    }
    None
}

#[derive(Clone, Copy)]
enum UpdateMode {
    Check,
    Install,
}

/// A canonical path in the native registry, with aliases resolved.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct BuiltinRoute<'a>(pub(crate) Vec<&'a str>);

struct BuiltinInvocation<'a> {
    route: BuiltinRoute<'a>,
    args: &'a ArgMatches,
}

struct ExecutableInvocation<'a> {
    route: OptionalRoute,
    args: Vec<&'a OsStr>,
    config_root: Option<&'a OsStr>,
}

#[implements(
    "FR-048-AC-12",
    "FR-049-AC-1",
    "FR-049-AC-2",
    "FR-049-AC-6",
    "FR-049-AC-7"
)]
pub(crate) fn run(
    selected: Selection<'_>,
    providers: &impl Providers,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    match selected.0 {
        Operation::Help(definition) => {
            let help = crate::help::render(&mut definition.clone(), output.renderer);
            write_output(output.stdout, help.as_bytes())
        }
        Operation::Version(format) => version(format, output.stdout),
        Operation::Completion(shell) => completion(shell, output.stdout),
        Operation::Update(mode) => update(mode, output.stdout),
        Operation::Builtin(invocation) => {
            providers.builtin(invocation.route, invocation.args, output)
        }
        Operation::Executable(invocation) => passthrough(invocation, providers),
    }
}

#[implements(
    "FR-047-AC-1",
    "FR-047-AC-2",
    "FR-047-AC-14",
    "FR-049-AC-2",
    "FR-049-AC-7"
)]
pub(crate) fn select<'a>(
    command: &'a Command,
    matches: &'a ArgMatches,
) -> Result<Selection<'a>, HostError> {
    let mut path = Vec::new();
    let mut definition = command;
    let mut parsed = matches;
    while let Some((name, child)) = parsed.subcommand() {
        let Some(subcommand) = definition.find_subcommand(name) else {
            return match path.as_slice() {
                [] => match OptionalRoute::from_name(name) {
                    Some(route) => Ok(Selection(Operation::Executable(ExecutableInvocation {
                        route,
                        args: child.get_raw("").into_iter().flatten().collect(),
                        config_root: matches
                            .get_one::<OsString>("config-root")
                            .map(OsString::as_os_str),
                    }))),
                    None => Err(HostError::UnknownCommand),
                },
                ["local", "cluster"] if name == "up" => Err(HostError::RemovedClusterUp),
                _ => Err(HostError::UnknownCommand),
            };
        };
        path.push(name);
        definition = subcommand;
        parsed = child;
    }

    let operation = match path.as_slice() {
        ["version"] => Operation::Version(VersionFormat::selected(parsed)),
        ["completion"] => Operation::Completion(parsed.get_one::<Shell>("shell").copied().ok_or(
            HostError::InvalidInvocation("A completion shell is required."),
        )?),
        ["update"] if parsed.contains_id("registry") => return Err(HostError::UnsupportedRegistry),
        ["update"] => Operation::Update(if parsed.get_flag("check") {
            UpdateMode::Check
        } else {
            UpdateMode::Install
        }),
        _ if definition.has_subcommands() && path.as_slice() != ["modules"] => {
            Operation::Help(definition)
        }
        _ => Operation::Builtin(BuiltinInvocation {
            route: canonical_route(path),
            args: parsed,
        }),
    };
    Ok(Selection(operation))
}

fn canonical_route(path: Vec<&str>) -> BuiltinRoute<'_> {
    if let [name] = path.as_slice()
        && let Some((_, target)) = ALIASES.iter().find(|(alias, _)| alias == name)
    {
        return BuiltinRoute(vec!["local", target]);
    }
    BuiltinRoute(path)
}

#[derive(Serialize)]
struct VersionReport {
    version: &'static str,
    revision: &'static str,
    source_state: &'static str,
}

fn version(format: VersionFormat, stdout: &mut impl Write) -> Result<ExitCode, HostError> {
    if matches!(format, VersionFormat::Json) {
        let version = VersionReport {
            version: env!("CARGO_PKG_VERSION"),
            revision: env!("IX_SOURCE_REVISION"),
            source_state: env!("IX_SOURCE_STATE"),
        };
        let output = ix_cli_kit::json::encode_canonical(&version, false)
            .map_err(HostError::OutputEncoding)?;
        return result_line(stdout, &output);
    }
    result_line(stdout, &format!("ix {LONG_VERSION}"))
}

fn completion(shell: Shell, stdout: &mut impl Write) -> Result<ExitCode, HostError> {
    let mut output = Vec::new();
    clap_complete::generate(shell, &mut routes::command(), "ix", &mut output);
    write_output(stdout, &output)
}

fn update(mode: UpdateMode, stdout: &mut impl Write) -> Result<ExitCode, HostError> {
    let action = match mode {
        UpdateMode::Check => "check for a newer Rust IX release",
        UpdateMode::Install => "update Rust IX",
    };
    result_line(
        stdout,
        &format!(
            "To {action}, visit https://github.com/agent-ix/ix-cli/releases or use your installation manager."
        ),
    )
}

fn result_line(stdout: &mut impl Write, message: &str) -> Result<ExitCode, HostError> {
    write_result(stdout, message).map_err(HostError::OutputWrite)?;
    stdout.flush().map_err(HostError::OutputWrite)?;
    Ok(Outcome::Ok.into())
}

pub(crate) fn write_output(stdout: &mut impl Write, output: &[u8]) -> Result<ExitCode, HostError> {
    stdout
        .write_all(output)
        .and_then(|()| stdout.flush())
        .map_err(HostError::OutputWrite)?;
    Ok(Outcome::Ok.into())
}

#[implements("FR-047-AC-8", "FR-049-AC-3", "FR-049-AC-4", "FR-049-AC-5")]
fn passthrough(
    invocation: ExecutableInvocation<'_>,
    providers: &impl Providers,
) -> Result<ExitCode, HostError> {
    let route = invocation.route;
    let name = route.name();
    let path = providers
        .entrypoint(route)
        .ok_or(HostError::OptionalUnavailable {
            route: name,
            activation: route.activation(),
        })?;
    if !path.is_absolute() {
        return Err(HostError::ProviderPath(name));
    }

    let mut command = ProcessCommand::new(path);
    command.args(invocation.args).env_clear();
    if let Some(root) = invocation.config_root {
        command.env("IX_CONFIG_ROOT", root);
    }

    let mut child = command.spawn().map_err(|source| HostError::ProviderSpawn {
        route: name,
        source,
    })?;
    let status = child.wait().map_err(|source| HostError::ProviderWait {
        route: name,
        source,
    })?;
    provider_status(name, status)
}

fn provider_status(route: &'static str, status: ExitStatus) -> Result<ExitCode, HostError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            let code = signal
                .checked_add(128)
                .and_then(|code| u8::try_from(code).ok())
                .ok_or(HostError::ChildStatus(route))?;
            return Ok(ExitCode::from(code));
        }
    }

    let code = status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .ok_or(HostError::ChildStatus(route))?;
    caller_exit_code(code).map_err(|_| HostError::ChildStatus(route))
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;
    use std::process::ExitCode;

    use clap::ArgMatches;
    use ix_cli_kit::Outcome;
    use ix_cli_kit::exit::RESERVED_COMMAND_NOT_FOUND;
    use ix_trace_rs::trace;

    use super::{BuiltinRoute, HostError, InvocationOutput, OptionalRoute, Providers};
    use crate::terminal::Terminal;

    struct Fixture<'a>(&'a Path);

    impl Providers for Fixture<'_> {
        fn entrypoint(&self, route: OptionalRoute) -> Option<&Path> {
            (route == OptionalRoute::Flow).then_some(self.0)
        }
    }

    struct HaltFixture;

    impl Providers for HaltFixture {
        fn builtin(
            &self,
            route: BuiltinRoute<'_>,
            args: &ArgMatches,
            _output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
        ) -> Result<ExitCode, HostError> {
            assert_eq!(route, BuiltinRoute(vec!["local", "halt"]));
            assert!(args.get_flag("yes"));
            assert_eq!(
                args.get_many::<String>("services")
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                ["svc"]
            );
            assert_eq!(
                args.get_one::<OsString>("config-root")
                    .map(OsString::as_os_str),
                Some(OsStr::new("fixture-root"))
            );
            Ok(Outcome::Ok.into())
        }

        fn entrypoint(&self, _route: OptionalRoute) -> Option<&Path> {
            None
        }
    }

    #[trace("FR-047-AC-1", "FR-049-AC-7")]
    #[test]
    fn aliases_dispatch_the_canonical_route_with_identical_validated_arguments() {
        for spelling in [&["down"][..], &["local", "halt"]] {
            let args = ["ix", "--config-root=fixture-root"]
                .into_iter()
                .chain(spelling.iter().copied())
                .chain(["--yes", "svc"])
                .map(OsString::from)
                .collect::<Vec<_>>();
            let exit = crate::execute(
                &args,
                &HaltFixture,
                &mut Vec::new(),
                &mut Vec::new(),
                &Terminal::piped(),
            );
            assert_eq!(exit, ExitCode::SUCCESS);
        }
    }

    #[cfg(unix)]
    #[trace("FR-047-AC-8", "FR-049-AC-5")]
    #[test]
    fn passes_native_arguments_directly_to_a_provider() {
        let first = OsString::from_vec(vec![b' ', b'-', 0xff]);
        let second = OsString::from_vec(vec![b' ', b'-', 0xfe]);
        let args = [
            OsString::from("ix"),
            OsString::from("flow"),
            first,
            OsString::from("!="),
            second,
        ];
        let exit = crate::execute(
            &args,
            &Fixture(Path::new("/bin/test")),
            &mut Vec::new(),
            &mut Vec::new(),
            &Terminal::piped(),
        );
        assert_eq!(exit, ExitCode::SUCCESS);
    }

    fn run_child(executable: &Path, args: &[&str]) -> (ExitCode, Vec<u8>) {
        let args = ["ix", "--diagnostics-format=json", "flow"]
            .into_iter()
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect::<Vec<_>>();
        let mut stderr = Vec::new();
        let exit = crate::execute(
            &args,
            &Fixture(executable),
            &mut Vec::new(),
            &mut stderr,
            &Terminal::piped(),
        );
        (exit, stderr)
    }

    const RESERVED_FIXTURE: &str = "dispatch::tests::fixture_reserved_exit";
    #[cfg(unix)]
    const SIGNAL_FIXTURE: &str = "dispatch::tests::fixture_signal_exit";

    fn fixture_selected(name: &str) -> bool {
        std::env::args_os()
            .skip_while(|arg| arg != "--exact")
            .nth(1)
            .is_some_and(|arg| arg == name)
    }

    #[test]
    #[ignore = "Subprocess fixture for reserved_child_exit_becomes_internal"]
    fn fixture_reserved_exit() {
        if fixture_selected(RESERVED_FIXTURE) {
            std::process::exit(i32::from(RESERVED_COMMAND_NOT_FOUND));
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "Subprocess fixture for preserves_permitted_nonzero_exit_and_signal"]
    fn fixture_signal_exit() -> std::io::Result<()> {
        if fixture_selected(SIGNAL_FIXTURE) {
            let _status = std::process::Command::new("/bin/kill")
                .args(["-s", "TERM"])
                .arg(std::process::id().to_string())
                .status()?;
        }
        Ok(())
    }

    #[trace("FR-047-AC-8", "FR-049-AC-5")]
    #[test]
    fn reserved_child_exit_becomes_internal() -> Result<(), Box<dyn std::error::Error>> {
        let executable = std::env::current_exe()?;
        let (exit, stderr) = run_child(&executable, &["--ignored", "--exact", RESERVED_FIXTURE]);
        assert_eq!(exit, Outcome::Internal.into());
        let record: serde_json::Value = serde_json::from_slice(&stderr)?;
        assert_eq!(
            record.get("kind").and_then(serde_json::Value::as_str),
            Some("provider_failed")
        );
        Ok(())
    }

    #[cfg(unix)]
    #[trace("FR-047-AC-8", "FR-049-AC-5")]
    #[test]
    fn preserves_permitted_nonzero_exit_and_signal() -> std::io::Result<()> {
        let executable = std::env::current_exe()?;
        for (path, args, expected) in [
            (Path::new("/bin/test"), &["left", "=", "right"][..], 1),
            (
                executable.as_path(),
                &["--ignored", "--exact", SIGNAL_FIXTURE][..],
                143,
            ),
        ] {
            let (exit, stderr) = run_child(path, args);
            assert_eq!(exit, ExitCode::from(expected), "{args:?}");
            assert!(stderr.is_empty(), "{args:?}: {stderr:?}");
        }
        Ok(())
    }
}
