// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Dispatch parsed routes and preserve executable provider outcomes (FR-047).

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{ArgMatches, Command};
use clap_complete::Shell;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::write_result;
use ix_marketplace::NativeFetcher;
use ix_marketplace::execution::{ModuleRegistry, Supervision};
use ix_marketplace::lifecycle::InstalledModules;
use ix_module::protocol::BrokerFailure;
use ix_trace_rs::implements;
use ix_ui::{Renderer, TerminalSession};
use serde::{Deserialize, Serialize};

use crate::LONG_VERSION;
use crate::cluster::{self, Route as ClusterRoute};
use crate::deployment::{LocalOperation, Process, local_operations};
use crate::diagnostics::HostError;
use crate::marketplace;
use crate::modules::{self, ModuleError, ModuleInvocation, ModuleSelection};
use crate::optional::OptionalRoute;
use crate::routes::{self, ALIASES};

pub(crate) struct InvocationOutput<'a, 'writer, W: Write, E: Write> {
    pub(crate) stdout: &'a mut W,
    pub(crate) renderer: Renderer,
    pub(crate) terminal: &'a mut TerminalSession<'writer, E>,
    /// The exit status is the failure of a command that the operator gave, not of `ix`.
    pub(crate) command_failed: bool,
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

    /// Follow a successful built-in command without changing its result.
    fn completed(
        &self,
        _args: &ArgMatches,
        _output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) {
    }

    /// Name the cluster settings files that the command that starts now cannot use.
    fn ignored_settings(
        &self,
        _args: &ArgMatches,
        _output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) {
    }

    /// Name the stored settings that need the operator's confirmation.
    ///
    /// This follows the output of the command and cannot change its result.
    fn unconfirmed_settings(
        &self,
        _args: &ArgMatches,
        _output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) {
    }

    /// Read one snapshot of the active installation set.
    fn modules(&self) -> ModuleRegistry<'_> {
        ModuleRegistry::new(routes::reserved_roots())
    }

    /// Prepare to supervise this invocation's child.
    fn supervision(&self) -> io::Result<Supervision> {
        Supervision::process()
    }
}

pub(crate) struct BaseDistribution<'a> {
    args: &'a [OsString],
    installed: OnceCell<InstalledModules>,
    operations: OnceCell<Vec<LocalOperation<Process>>>,
    catalog_fetcher: fn() -> NativeFetcher<'static>,
}

impl<'a> BaseDistribution<'a> {
    pub(crate) const fn new(args: &'a [OsString]) -> Self {
        Self {
            args,
            installed: OnceCell::new(),
            operations: OnceCell::new(),
            catalog_fetcher: NativeFetcher::new,
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) const fn with_catalog_fixture(
        args: &'a [OsString],
        catalog_fetcher: fn() -> NativeFetcher<'static>,
    ) -> Self {
        Self {
            args,
            installed: OnceCell::new(),
            operations: OnceCell::new(),
            catalog_fetcher,
        }
    }
}

impl Providers for BaseDistribution<'_> {
    #[implements("FR-131-AC-1", "FR-131-AC-4", "FR-163-AC-1")]
    fn modules(&self) -> ModuleRegistry<'_> {
        let installed = self
            .installed
            .get_or_init(|| crate::installed::compose(self.args));
        let mut registry = ModuleRegistry::new(routes::reserved_roots());
        if installed.register(&mut registry).is_err() {
            // Publication admits no conflicting owners, so the records disagree.
            registry = ModuleRegistry::new(routes::reserved_roots());
            registry.mark_unavailable(BrokerFailure::StateInvalid);
        }
        for operation in self
            .operations
            .get_or_init(|| local_operations(&Arc::new(Process::default()), self.args))
        {
            registry.register_operation(operation);
        }
        registry
    }

    #[implements(
        "FR-072-AC-4",
        "FR-073-AC-5",
        "FR-074-AC-3",
        "FR-077-AC-1",
        "FR-077-AC-2",
        "FR-077-AC-3",
        "FR-207-AC-1",
        "FR-207-AC-2",
        "FR-207-AC-3",
        "FR-207-AC-4"
    )]
    fn builtin(
        &self,
        route: BuiltinRoute<'_>,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        match route.0.as_slice() {
            ["config", "takeover"] => crate::takeover::run(args, output),
            ["config", action] => crate::config::run(action, args, output),
            ["update"] if args.get_flag("modules") || args.contains_id("module") => {
                crate::module_updates::update(args, self.catalog_fetcher, output)
            }
            ["update"] => crate::update::run(args, output),
            ["doctor"] => crate::doctor::run(args, output),
            ["local", "ephemeral", "run"] => crate::ephemeral::run(args, output),
            ["local", "ephemeral", "cleanup"] => crate::ephemeral::cleanup(output),
            ["local", "init"] => {
                let mut events = crate::events::AppEvents::default();
                crate::deployment::init_observed(&Process::new(args), args, output, &mut events)
            }
            ["local", "up"] => {
                let mut events = crate::events::AppEvents::default();
                let result =
                    crate::deployment::run_observed(&Process::new(args), args, output, &mut events);
                let preview =
                    args.get_flag("plan") || args.get_flag("diff") || args.get_flag("dry-run");
                if !preview && result.is_ok() && events.deployment_completion().is_none() {
                    return Err(HostError::InvalidInvocation(
                        "Deployment did not emit a terminal event.",
                    ));
                }
                result
            }
            ["local", "halt"] => {
                let mut events = crate::events::AppEvents::default();
                let result = crate::deployment::halt_observed(
                    &Process::new(args),
                    args,
                    output,
                    &mut events,
                );
                let _completion = events.deployment_completion();
                result
            }
            ["local", "release", "remove"] => {
                let mut events = crate::events::AppEvents::default();
                let result = crate::deployment::remove_observed(
                    &Process::new(args),
                    args,
                    output,
                    &mut events,
                );
                if result.is_ok() && events.deployment_completion().is_none() {
                    return Err(HostError::InvalidInvocation(
                        "Release removal did not emit a terminal event.",
                    ));
                }
                result
            }
            ["local", "list"] if args.get_flag("json") => {
                let mut events = crate::events::AppEvents::default();
                cluster::run_observed(ClusterRoute::Status, args, output, &mut events)
            }
            ["local", "catalog" | "list"] => {
                crate::deployment::list(&Process::new(args), args, output)
            }
            ["local", "refresh"] => crate::deployment::refresh(&Process::new(args), args, output),
            ["local", "admin-reset"] => {
                let mut events = crate::events::AppEvents::default();
                let result =
                    crate::identity::run_observed(&["reset-admin"], args, output, &mut events);
                if events.identity_completion().is_none() {
                    return Err(HostError::InvalidInvocation(
                        "Identity operation did not emit a terminal event.",
                    ));
                }
                result
            }
            ["local", "auth", route @ ..] => {
                let mut events = crate::events::AppEvents::default();
                let result = crate::identity::run_observed(route, args, output, &mut events);
                if events.identity_completion().is_none() {
                    return Err(HostError::InvalidInvocation(
                        "Identity operation did not emit a terminal event.",
                    ));
                }
                result
            }
            ["local", "status"] | ["local", "cluster", "status"] => {
                let mut events = crate::events::AppEvents::default();
                cluster::run_observed(ClusterRoute::Status, args, output, &mut events)
            }
            ["local", "cluster", "create"] => {
                let mut events = crate::events::AppEvents::default();
                cluster::run_observed(ClusterRoute::Create, args, output, &mut events)
            }
            ["local", "cluster", "start"] => {
                let mut events = crate::events::AppEvents::default();
                let result = cluster::run_observed(ClusterRoute::Start, args, output, &mut events);
                if result.is_ok() && events.cluster_completion().is_none() {
                    return Err(HostError::InvalidInvocation(
                        "Cluster start did not emit a terminal event.",
                    ));
                }
                result
            }
            ["local", "cluster", "stop"] => {
                let mut events = crate::events::AppEvents::default();
                let result = cluster::run_observed(ClusterRoute::Stop, args, output, &mut events);
                if result.is_ok() && events.cluster_completion().is_none() {
                    return Err(HostError::InvalidInvocation(
                        "Cluster stop did not emit a terminal event.",
                    ));
                }
                result
            }
            ["local", "cluster", "down"] => {
                let mut events = crate::events::AppEvents::default();
                cluster::run_observed(ClusterRoute::Down, args, output, &mut events)
            }
            ["local", "cluster", "refresh-cert"] => {
                let mut events = crate::events::AppEvents::default();
                cluster::run_observed(ClusterRoute::Refresh, args, output, &mut events)
            }
            ["elements", route @ ..] => {
                crate::elements::run(route, args, self.catalog_fetcher, output)
            }
            ["secrets", action] => {
                let mut events = crate::events::AppEvents::default();
                let result = crate::secrets::run_observed(action, args, output, &mut events);
                if result.is_ok() && events.secret_report().is_none() {
                    return Err(HostError::InvalidInvocation(
                        "Credential operation did not emit a terminal event.",
                    ));
                }
                result
            }
            ["secrets", "age", "import"] => crate::secrets::import(args, output),
            ["tunnel", route] => {
                let mut events = crate::events::AppEvents::default();
                let result = crate::tunnel::run_observed(route, args, output, &mut events);
                if matches!(*route, "status" | "expose" | "unexpose")
                    && result.is_ok()
                    && events.tunnel_report().is_none()
                {
                    return Err(HostError::InvalidInvocation(
                        "Tunnel operation did not emit a terminal event.",
                    ));
                }
                result
            }
            ["module", action] => crate::authoring::run(action, args, self, output),
            path if crate::lifecycle::selected(path) => {
                crate::lifecycle::run(path, args, self.catalog_fetcher, output)
            }
            path => {
                let selected = marketplace::Route::from_path(path)
                    .ok_or_else(|| HostError::BuiltinUnavailable(path.join(" ")))?;
                marketplace::Invocation::bind(selected, args)?.run(self.catalog_fetcher, output)
            }
        }
    }

    fn completed(
        &self,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) {
        crate::update::automatic(args, self.catalog_fetcher, output);
    }

    fn ignored_settings(
        &self,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) {
        crate::config::report_ignored(args, output);
    }

    fn unconfirmed_settings(
        &self,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) {
        crate::config::report_unconfirmed(args, output);
    }
}

enum Operation<'a> {
    Help(Box<Command>),
    Version(VersionFormat),
    Completion(Shell),
    Builtin(BuiltinInvocation<'a>),
    Module {
        invocation: ModuleInvocation<'a>,
        config_root: Option<&'a OsStr>,
    },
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

impl<'a> Selection<'a> {
    pub(crate) const fn uses_configured_theme(&self) -> bool {
        matches!(
            self.0,
            Operation::Builtin(_)
                | Operation::Module {
                    invocation: ModuleInvocation::Structured { .. },
                    ..
                }
        )
    }

    /// The arguments of a built-in command that uses the cluster settings.
    #[implements("FR-075-AC-7")]
    pub(crate) fn cluster_settings(&self) -> Option<&'a ArgMatches> {
        let Operation::Builtin(invocation) = &self.0 else {
            return None;
        };
        matches!(*invocation.route.0, ["local" | "tunnel", ..]).then_some(invocation.args)
    }

    /// The arguments of a built-in command after which doubtful settings are reported.
    ///
    /// A doctor always reports them. Another command does so where a person reads stderr.
    #[implements("FR-204-AC-4")]
    pub(crate) fn settings_report(&self, terminal: bool) -> Option<&'a ArgMatches> {
        let Operation::Builtin(invocation) = &self.0 else {
            return None;
        };
        let doctor = matches!(*invocation.route.0, ["doctor"] | ["config", "doctor"]);
        (doctor || terminal).then_some(invocation.args)
    }

    #[implements("FR-088-AC-1", "FR-088-AC-5", "FR-089-AC-1")]
    pub(crate) fn telemetry_operation(&self) -> Option<ix_telemetry::Operation> {
        use ix_telemetry::Operation as Observed;

        let invocation = match &self.0 {
            Operation::Builtin(invocation) => invocation,
            Operation::Module { .. } => return Some(Observed::ModuleCommand),
            Operation::Help(_) | Operation::Version(_) | Operation::Completion(_) => return None,
        };
        // Not every route defines the flag.
        if matches!(
            invocation.args.try_get_one::<bool>("offline"),
            Ok(Some(true))
        ) {
            return None;
        }
        Some(match invocation.route.0.as_slice() {
            ["config", _] => Observed::Config,
            ["secrets", ..] => Observed::Secrets,
            ["update"] => Observed::Update,
            ["doctor"] => Observed::Doctor,
            ["elements", ..] => Observed::Elements,
            ["tunnel", _] => Observed::Tunnel,
            ["module", _] => Observed::ModuleAuthoring,
            ["modules", "authority" | "grant" | "revoke"] => Observed::ModuleAuthority,
            ["install" | "link" | "uninstall" | "rollback" | "modules"]
            | ["modules", "lock" | "repair" | "pin" | "unpin"] => Observed::ModuleLifecycle,
            ["local", "release", "remove"]
            | [
                "local",
                "init" | "up" | "halt" | "list" | "catalog" | "refresh",
            ] => Observed::LocalDeployment,
            ["local", "status"] | ["local", "cluster", _] => Observed::LocalCluster,
            ["local", "ephemeral", _] => Observed::LocalEphemeral,
            ["local", "admin-reset"] | ["local", "auth", ..] => Observed::LocalIdentity,
            route => marketplace::Route::from_path(route)?.telemetry_operation(invocation.args),
        })
    }

    pub(crate) fn machine_result(&self) -> bool {
        match &self.0 {
            Operation::Version(VersionFormat::Json) => true,
            Operation::Builtin(invocation) => {
                marketplace::Route::from_path(&invocation.route.0)
                    .is_some_and(|route| route.machine_result(invocation.args))
                    || (crate::lifecycle::selected(&invocation.route.0)
                        || matches!(
                            *invocation.route.0,
                            ["module", "validate" | "package"]
                                | ["local", "up" | "status" | "list" | "catalog" | "refresh"]
                                | ["local", "cluster", "status" | "create"]
                                | ["local", "release", "remove"]
                        ))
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
            "version" | "search" | "up" | "list" | "modules" | "install" | "link" | "rollback"
            | "uninstall",
        ) => true,
        Some("local") => match route_token(&mut args) {
            Some("cluster") => matches!(route_token(&mut args), Some("status" | "create")),
            Some("release") => matches!(route_token(&mut args), Some("remove")),
            route => matches!(
                route,
                Some("up" | "status" | "list" | "catalog" | "refresh")
            ),
        },
        Some("module") => matches!(route_token(&mut args), Some("validate" | "package")),
        Some("tunnel") => matches!(route_token(&mut args), Some("status")),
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

/// A canonical path in the native registry, with aliases resolved.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct BuiltinRoute<'a>(pub(crate) Vec<&'a str>);

impl BuiltinRoute<'_> {
    /// Whether a notice or an automatic update may follow this route.
    ///
    /// A module test leaves signal actions that would end the host in the middle of
    /// an installation. A local command can leave interrupts without any effect.
    #[implements("FR-142-AC-2")]
    fn allows_automatic_work(&self) -> bool {
        !matches!(
            self.0.as_slice(),
            ["update" | "doctor"] | ["module", "test"] | ["local", ..]
        )
    }
}

struct BuiltinInvocation<'a> {
    route: BuiltinRoute<'a>,
    args: &'a ArgMatches,
}

#[implements(
    "FR-048-AC-12",
    "FR-049-AC-1",
    "FR-049-AC-2",
    "FR-049-AC-6",
    "FR-049-AC-7"
)]
pub(crate) fn run<'modules>(
    selected: Selection<'_>,
    providers: &impl Providers,
    modules: impl FnOnce() -> &'modules ModuleRegistry<'modules>,
    supervision: &OnceCell<Supervision>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    match selected.0 {
        Operation::Help(mut definition) => {
            let help = crate::help::render(&mut definition, output.renderer);
            write_output(output.stdout, help.as_bytes())
        }
        Operation::Version(format) => version(format, output.stdout),
        Operation::Completion(shell) => completion(shell, modules(), output.stdout),
        Operation::Builtin(invocation) => {
            let followed = invocation.route.allows_automatic_work();
            let exit = providers.builtin(invocation.route, invocation.args, output)?;
            if followed && exit == ExitCode::SUCCESS {
                providers.completed(invocation.args, output);
            }
            Ok(exit)
        }
        Operation::Module {
            invocation,
            config_root,
        } => modules::run(
            invocation,
            modules(),
            providers
                .supervision()
                .map(|started| supervision.get_or_init(|| started)),
            config_root,
            output,
        ),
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
    modules: impl FnOnce() -> &'a ModuleRegistry<'a>,
) -> Result<Selection<'a>, HostError> {
    let mut path = Vec::new();
    let mut definition = command;
    let mut parsed = matches;
    while let Some((name, child)) = parsed.subcommand() {
        let Some(subcommand) = definition.find_subcommand(name) else {
            return match path.as_slice() {
                [] => external(name, child, matches, modules()),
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
        _ if definition.has_subcommands() && path.as_slice() != ["modules"] => {
            Operation::Help(Box::new(definition.clone()))
        }
        _ => Operation::Builtin(BuiltinInvocation {
            route: canonical_route(path),
            args: parsed,
        }),
    };
    Ok(Selection(operation))
}

/// Bind a root outside the built-in tree to an active module or its reservation.
#[implements("FR-049-AC-3", "FR-049-AC-8")]
fn external<'a>(
    name: &str,
    args: &'a ArgMatches,
    matches: &'a ArgMatches,
    modules: &'a ModuleRegistry<'a>,
) -> Result<Selection<'a>, HostError> {
    let command = modules
        .command(name)
        .map_err(|error| ModuleError::new(name, error))?;
    let Some(command) = command else {
        if let Some(module) = modules.assigned_provider(name) {
            return Err(HostError::OptionalUnavailable {
                route: name.to_owned(),
                activation: format!("ix install {module}"),
            });
        }
        return Err(
            OptionalRoute::from_name(name).map_or(HostError::UnknownCommand, |route| {
                HostError::OptionalUnavailable {
                    route: route.name().to_owned(),
                    activation: route.activation().to_owned(),
                }
            }),
        );
    };
    let args = args.get_raw("").into_iter().flatten().collect::<Vec<_>>();
    Ok(Selection(match modules::select(command, &args)? {
        ModuleSelection::Help(definition) => Operation::Help(definition),
        ModuleSelection::Run(invocation) => Operation::Module {
            invocation,
            config_root: matches
                .get_one::<OsString>("config-root")
                .map(OsString::as_os_str),
        },
    }))
}

fn canonical_route(path: Vec<&str>) -> BuiltinRoute<'_> {
    if let [name] = path.as_slice()
        && let Some((_, target)) = ALIASES.iter().find(|(alias, _)| alias == name)
    {
        return BuiltinRoute(vec!["local", target]);
    }
    BuiltinRoute(path)
}

/// The `version --json` result.
///
/// A host also reads this report from the binary that replaces it, so a later
/// release may add members.
#[derive(Deserialize, Serialize)]
pub(crate) struct VersionReport {
    pub(crate) version: Cow<'static, str>,
    pub(crate) revision: Cow<'static, str>,
    pub(crate) source_state: Cow<'static, str>,
    /// Persisted record formats. A binary that predates this member has none.
    #[serde(default)]
    pub(crate) state_formats: BTreeMap<Cow<'static, str>, u8>,
}

fn version(format: VersionFormat, stdout: &mut impl Write) -> Result<ExitCode, HostError> {
    if matches!(format, VersionFormat::Json) {
        let version = VersionReport {
            version: Cow::Borrowed(env!("CARGO_PKG_VERSION")),
            revision: Cow::Borrowed(env!("IX_SOURCE_REVISION")),
            source_state: Cow::Borrowed(env!("IX_SOURCE_STATE")),
            state_formats: ix_marketplace::STATE_FORMATS
                .into_iter()
                .chain([("tunnel-exposures", ix_tunnel::STATE_VERSION)])
                .map(|(name, format)| (Cow::Borrowed(name), format))
                .collect(),
        };
        let output = ix_cli_kit::json::encode_canonical(&version, false)
            .map_err(HostError::OutputEncoding)?;
        return result_line(stdout, &output);
    }
    result_line(stdout, &format!("ix {LONG_VERSION}"))
}

fn completion(
    shell: Shell,
    modules: &ModuleRegistry<'_>,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let mut output = Vec::new();
    let mut definition = modules::inert(modules::extend(routes::command(), modules));
    clap_complete::generate(shell, &mut definition, "ix", &mut output);
    write_output(stdout, &output)
}

pub(crate) fn result_line(stdout: &mut impl Write, message: &str) -> Result<ExitCode, HostError> {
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

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::io::Write;
    use std::process::ExitCode;

    use clap::ArgMatches;
    use ix_cli_kit::Outcome;
    use ix_trace_rs::trace;

    use super::{BuiltinRoute, HostError, InvocationOutput, Providers};
    use crate::terminal::Terminal;

    #[trace("FR-088-AC-1", "FR-088-AC-5")]
    #[test]
    #[allow(clippy::panic)]
    fn every_native_operation_route_selects_its_catalog_identifier() {
        use ix_telemetry::Operation as Observed;

        let command = crate::routes::command();
        let selected = |line: &str| {
            let matches = command
                .clone()
                .try_get_matches_from(std::iter::once("ix").chain(line.split(' ')))
                .unwrap_or_else(|error| panic!("{line}: {error}"));
            let registry =
                ix_marketplace::execution::ModuleRegistry::new(crate::routes::reserved_roots());
            super::select(&command, &matches, || &registry)
                .unwrap_or_else(|_| panic!("{line}: not selected"))
                .telemetry_operation()
        };
        for (line, expected) in [
            ("update", Some(Observed::Update)),
            ("update --check", Some(Observed::Update)),
            ("update --offline", None),
            ("doctor", Some(Observed::Doctor)),
            ("elements tap list", Some(Observed::Elements)),
            ("elements list", Some(Observed::Elements)),
            ("elements list --offline", None),
            ("module new a/b", Some(Observed::ModuleAuthoring)),
            ("module validate .", Some(Observed::ModuleAuthoring)),
            ("modules", Some(Observed::ModuleLifecycle)),
            ("modules repair", Some(Observed::ModuleLifecycle)),
            ("modules pin a/b", Some(Observed::ModuleLifecycle)),
            ("modules unpin a/b", Some(Observed::ModuleLifecycle)),
            ("install a/b", Some(Observed::ModuleLifecycle)),
            ("install a/b --offline", None),
            ("link .", Some(Observed::ModuleLifecycle)),
            ("uninstall a", Some(Observed::ModuleLifecycle)),
            ("rollback a", Some(Observed::ModuleLifecycle)),
            ("modules authority", Some(Observed::ModuleAuthority)),
            (
                "modules grant a/b c --operation d --audience e",
                Some(Observed::ModuleAuthority),
            ),
            ("modules revoke --grant g", Some(Observed::ModuleAuthority)),
            ("up", Some(Observed::LocalDeployment)),
            ("down", Some(Observed::LocalDeployment)),
            ("list", Some(Observed::LocalDeployment)),
            ("local init", Some(Observed::LocalDeployment)),
            ("local refresh", Some(Observed::LocalDeployment)),
            ("local status", Some(Observed::LocalCluster)),
            ("local cluster stop", Some(Observed::LocalCluster)),
            (
                "local ephemeral run --profile a/b:c -- true",
                Some(Observed::LocalEphemeral),
            ),
            ("local ephemeral cleanup", Some(Observed::LocalEphemeral)),
            ("local admin-reset", Some(Observed::LocalIdentity)),
            ("local auth tenant list a@b", Some(Observed::LocalIdentity)),
            ("tunnel status", Some(Observed::Tunnel)),
            ("version", None),
            ("completion bash", None),
        ] {
            assert_eq!(selected(line), expected, "{line}");
        }
    }

    #[trace("FR-088-AC-5")]
    #[test]
    #[allow(clippy::panic)]
    fn only_version_and_completion_have_no_identifier() {
        // Required arguments are left out, because only the route selects the identifier.
        let command = crate::routes::command().ignore_errors(true);
        let registry =
            ix_marketplace::execution::ModuleRegistry::new(crate::routes::reserved_roots());
        let mut routes = std::collections::BTreeSet::new();
        crate::routes::tests::leaf_routes(&command, "", &mut routes);
        let unobserved = routes
            .into_iter()
            .filter(|route| {
                let matches = command
                    .clone()
                    .try_get_matches_from(std::iter::once("ix").chain(route.split(' ')))
                    .unwrap_or_else(|error| panic!("{route}: {error}"));
                !super::select(&command, &matches, || &registry)
                    .is_ok_and(|selection| selection.telemetry_operation().is_some())
            })
            .collect::<Vec<_>>();
        assert_eq!(unobserved, ["completion", "version"]);
    }

    #[trace("FR-142-AC-2")]
    #[test]
    fn automatic_work_follows_no_update_doctor_module_test_or_local_command() {
        for (route, allowed) in [
            (vec!["update"], false),
            (vec!["doctor"], false),
            (vec!["module", "test"], false),
            (vec!["local", "status"], false),
            (vec!["local", "cluster", "status"], false),
            (vec!["local", "cluster", "start"], false),
            (vec!["local", "cluster", "stop"], false),
            (vec!["local", "cluster", "down"], false),
            (vec!["local", "cluster", "refresh-cert"], false),
            (vec!["local", "auth", "create-user"], false),
            (vec!["local", "admin-reset"], false),
            (vec!["module", "validate"], true),
            (vec!["marketplace", "list"], true),
        ] {
            assert_eq!(
                BuiltinRoute(route.clone()).allows_automatic_work(),
                allowed,
                "{route:?}"
            );
        }
    }

    #[trace("FR-048-AC-7", "FR-209-AC-5", "FR-162-AC-10")]
    #[test]
    fn every_status_route_keeps_its_machine_form_after_a_parse_error() {
        for (line, machine) in [
            ("ix local status --json --unknown", true),
            ("ix local cluster status --json --unknown", true),
            ("ix local list --json --unknown", true),
            ("ix local catalog --json --unknown", true),
            ("ix local cluster stop --json", false),
            ("ix local cluster status --unknown", false),
        ] {
            let args: Vec<_> = line.split(' ').map(OsString::from).collect();
            assert_eq!(
                super::machine_result_on_parse_error(&args),
                machine,
                "{line}"
            );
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
}
