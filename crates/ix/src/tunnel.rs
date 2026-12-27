// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Tunnel routes, credential setup and the cluster-start hook (FR-121 through FR-129).

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::Write;
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::streams::{Record, Severity};
use ix_cluster::{Cluster, ClusterIdentity, Context, Executor, SystemExecutor, Target, TunnelHook};
use ix_config::{ConfigRoots, ConfigStore, LOCAL, Namespace as Schema, Origin};
use ix_deploy::{
    CredentialSource, DeployError, DeployErrorCode, DeployEvent, DeployProgress, LiveOptions,
    LiveParts, LiveSession, ReleaseKey, ReleaseName, TunnelRevision,
};
use ix_discovery::Namespace;
use ix_secrets::{Keyring, SecretValue, SecretsError, SecretsErrorCode, Session};
use ix_trace_rs::implements;
use ix_tunnel::{
    Authority, ChartOrigin, Classification, ConnectorChart, ConnectorOutcome, Credentials,
    DeferredCleanup, Error, ErrorCode, ExposeOutcome, ExposureLifecycleState, ExposureState,
    ExposureUnknownReason, Hostname, LegacyScope, PendingKind, ProfileAuthority, ReconcileRow,
    RowOutcome, Selector, Settings, StartReport, StateStore, StatusReport, StatusSummary, Tunnel,
    TunnelDomain, TunnelOperation, TunnelOutcome, TunnelReport, Workload,
};
use ix_ui::{Completion, FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind};

use crate::cluster::Ambient;
use crate::config::{invocation_roots, process_env};
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::events::{AppEvent, AppEvents};
use crate::secrets::{CLOUDFLARE_TUNNEL, GHCR, invocation_session, legacy_ghcr_value};

#[cfg(test)]
#[path = "tunnel_tests.rs"]
mod tests;

const DOMAIN_KEY: &str = "tunnel.baseDomain";
const SETTINGS: [Schema; 1] = [LOCAL];

/// A validated operation that needs the selected cluster.
enum Request {
    Up,
    Down,
    Status,
    Expose(Selector, Option<Hostname>),
    Unexpose(Selector),
}

impl Request {
    #[implements("FR-126-AC-2", "FR-127-AC-2")]
    fn parse(route: &str, args: &ArgMatches) -> Result<Self, HostError> {
        let text = |name| args.get_one::<String>(name).map(String::as_str);
        let selector = || -> Result<Selector, HostError> {
            let app =
                text("app").ok_or(HostError::InvalidInvocation("A release name is required."))?;
            Ok(Selector {
                name: ReleaseName::try_new(app)
                    .map_err(|error| Error::new(ErrorCode::Invalid, error.to_string()))?,
                namespace: text("namespace")
                    .map(|name| {
                        Namespace::try_new(name)
                            .map_err(|_| Error::new(ErrorCode::Invalid, "Invalid namespace."))
                    })
                    .transpose()?,
                legacy: text("resolve-legacy").map(LegacyScope::parse).transpose()?,
            })
        };
        Ok(match route {
            "up" => Self::Up,
            "down" => Self::Down,
            "status" => Self::Status,
            "expose" => Self::Expose(
                selector()?,
                text("hostname").map(Hostname::try_new).transpose()?,
            ),
            "unexpose" => Self::Unexpose(selector()?),
            _ => return Err(HostError::UnknownCommand),
        })
    }
}

#[implements("FR-123-AC-4", "FR-207-AC-3")]
pub(crate) fn run_observed(
    route: &str,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut AppEvents,
) -> Result<ExitCode, HostError> {
    if route == "domain" {
        return domain(args, output);
    }
    let request = Request::parse(route, args)?;
    let authority = distribution(&invocation_roots(args)?);
    let credentials = if matches!(request, Request::Up) {
        // Without an admitted chart nothing below is reached, not even the credential lookup.
        let chart = authority.connector_chart()?;
        let session = invocation_session(args)?;
        let store = ConfigStore::new(invocation_roots(args)?, &SETTINGS)?;
        let vault = Vault {
            session: &session,
            registry_override: &legacy_ghcr_value,
        };
        let interactive = crate::cluster::has_prompt(args);
        let mut terminal = TerminalInput(output);
        let input = interactive.then_some(&mut terminal as &mut dyn SetupInput);
        Some(vault.start_credentials(&chart, &store, input)?)
    } else {
        None
    };
    let executor = SystemExecutor::process()?;
    let target = Target::try_new(std::env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let ambient = Ambient::capture()?;
    let bound = Cluster::connect(&executor, target, ambient.environment())?;
    let deployment = bound.deployment_context()?;
    let mut connector_removal = GuardedConnectorRemoval::new(&bound, &executor, &deployment);
    Operation {
        request: &request,
        credentials: credentials.as_ref(),
        cluster: &bound,
        executor: &executor,
        authority: &authority,
        target: &deployment,
    }
    .perform(args, output, &mut connector_removal, events)
}

/// The admissions of this distribution, from the selected IX root and its chart store.
pub(crate) fn distribution(roots: &ConfigRoots) -> ProfileAuthority {
    ProfileAuthority::new(roots.user(), crate::deployment::chart_packages(roots))
}

/// Read or change only the tunnel base domain.
#[implements("FR-121-AC-1", "FR-121-AC-2")]
fn domain(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let store = ConfigStore::new(invocation_roots(args)?, &SETTINGS)?;
    let title = "ix tunnel domain";
    if let Some(value) = args.get_one::<String>("domain") {
        let domain = TunnelDomain::try_new(value)?;
        let file = store.set("local", DOMAIN_KEY, domain.as_str())?;
        let summary = format!("Set local.{DOMAIN_KEY} in {}.", file.display());
        return render(
            output,
            title,
            &[(domain.as_str().to_owned(), "tunnel base domain".to_owned())],
            Completion::Success(&summary),
        );
    }
    let snapshot = store.snapshot("local", &process_env, &[])?;
    let settings = Settings::capture(&store, &snapshot)?;
    let origin = if is_default_domain(&snapshot) {
        "default"
    } else {
        "configured"
    };
    render(
        output,
        title,
        &[(settings.domain_text().to_owned(), origin.to_owned())],
        Completion::Success("New derived exposures use this domain."),
    )
}

fn is_default_domain(snapshot: &ix_config::ConfigSnapshot) -> bool {
    snapshot
        .origins(DOMAIN_KEY)
        .iter()
        .all(|origin| matches!(origin, Origin::Default))
}

/// Operator answers of the first tunnel start.
trait SetupInput {
    /// Ask for the masked tunnel token.
    fn token(&mut self) -> Result<SecretValue, HostError>;
    /// Ask for the base domain. An empty answer keeps the shown one.
    fn domain(&mut self, current: &str) -> Result<String, HostError>;
}

struct TerminalInput<'o, 'a, 'w, W: Write, E: Write>(&'o mut InvocationOutput<'a, 'w, W, E>);

impl<W: Write, E: Write> TerminalInput<'_, '_, '_, W, E> {
    fn ask(
        &mut self,
        message: &str,
        hint: Option<&str>,
        masked: bool,
    ) -> Result<PromptAnswer, HostError> {
        self.0
            .terminal
            .prompt(Prompt {
                message,
                hint,
                kind: PromptKind::Text { masked },
            })
            .map_err(|error| crate::secrets::prompt_error(error.kind()).into())
    }
}

impl<W: Write, E: Write> SetupInput for TerminalInput<'_, '_, '_, W, E> {
    fn token(&mut self) -> Result<SecretValue, HostError> {
        let PromptAnswer::Masked(value) =
            self.ask("Enter the Cloudflare tunnel token", None, true)?
        else {
            return Err(cancelled());
        };
        let value = value
            .into_string()
            .map_err(|error| crate::secrets::prompt_error(error.kind()))?;
        Ok(SecretValue::new(value))
    }

    fn domain(&mut self, current: &str) -> Result<String, HostError> {
        let hint = format!("Press Enter to keep {current}.");
        match self.ask("Enter the tunnel base domain", Some(&hint), false)? {
            PromptAnswer::Text(text) => Ok(text),
            _ => Err(cancelled()),
        }
    }
}

fn cancelled() -> HostError {
    SecretsError::from(SecretsErrorCode::Interrupted).into()
}

/// Credential lookup of one invocation.
struct Vault<'a, K, E> {
    session: &'a Session<K, E>,
    /// Compatible registry variables that rank below `IX_GHCR_TOKEN` and above the backend.
    registry_override: &'a dyn Fn() -> Result<Option<SecretValue>, SecretsError>,
}

impl<K: Keyring, E: Fn(&str) -> Option<OsString>> Vault<'_, K, E> {
    fn token(&self) -> Result<Option<SecretValue>, HostError> {
        let found = self
            .session
            .resolve(&CLOUDFLARE_TUNNEL.declaration()?, None)?;
        Ok(found.map(|found| found.value).filter(usable))
    }

    #[implements("FR-122-AC-1")]
    fn registry(&self, chart: &ConnectorChart) -> Result<Option<SecretValue>, HostError> {
        if matches!(chart.origin, ChartOrigin::Local(_)) {
            return Ok(None);
        }
        let declaration = GHCR.declaration()?;
        if !self.session.environment_overrides(&declaration)?
            && let Some(value) = (self.registry_override)()?
        {
            return Ok(Some(value));
        }
        match self.session.resolve(&declaration, None)? {
            Some(found) if usable(&found.value) => Ok(Some(found.value)),
            _ => Err(missing(
                "The connector chart needs a registry credential. Set IX_GHCR_TOKEN or store \
                 local.ghcr-token.",
            )),
        }
    }

    /// Resolve the credentials without any prompt or write.
    #[implements("FR-122-AC-1", "FR-129-AC-1")]
    fn silent_credentials(&self, chart: &ConnectorChart) -> Result<Credentials, HostError> {
        let token = self.token()?.ok_or_else(|| {
            missing(
                "No Cloudflare tunnel token is available. Set IX_CF_TUNNEL_TOKEN or store \
                 local.cloudflare-tunnel-token.",
            )
        })?;
        Ok(Credentials {
            token,
            registry: self.registry(chart)?,
        })
    }

    /// Resolve the credentials, and set up a missing token when the operator can answer.
    #[implements("FR-122-AC-1", "FR-122-AC-2", "FR-122-AC-3")]
    fn start_credentials(
        &self,
        chart: &ConnectorChart,
        store: &ConfigStore<'_>,
        input: Option<&mut dyn SetupInput>,
    ) -> Result<Credentials, HostError> {
        let (Some(input), None) = (input, self.token()?) else {
            return self.silent_credentials(chart);
        };
        let declaration = CLOUDFLARE_TUNNEL.declaration()?;
        self.session.preflight_write(&declaration)?;
        let registry = self.registry(chart)?;
        let snapshot = store.snapshot("local", &process_env, &[])?;
        let token = input.token()?;
        if !usable(&token) {
            return Err(Error::new(
                ErrorCode::Invalid,
                "The tunnel token is empty or contains whitespace. Nothing was stored.",
            )
            .into());
        }
        let domain = if is_default_domain(&snapshot) {
            let current = Settings::capture(store, &snapshot)?
                .domain_text()
                .to_owned();
            let answer = input.domain(&current)?;
            let answer = answer.trim();
            if answer.is_empty() || answer == current {
                None
            } else {
                Some(TunnelDomain::try_new(answer)?)
            }
        } else {
            None
        };
        if let Some(domain) = &domain {
            store.set("local", DOMAIN_KEY, domain.as_str())?;
        }
        self.session
            .set(&declaration, &token, &|| false)
            .map_err(|error| match &domain {
                Some(domain) => Error::new(
                    if error.code() == SecretsErrorCode::Interrupted {
                        ErrorCode::Interrupted
                    } else {
                        ErrorCode::Credential
                    },
                    format!(
                        "The domain {} is saved, but the tunnel token is not stored: {error} \
                         Run `ix tunnel up` again.",
                        domain.as_str()
                    ),
                )
                .into(),
                None => HostError::from(error),
            })?;
        Ok(Credentials { token, registry })
    }
}

fn usable(value: &SecretValue) -> bool {
    let text = value.expose_secret();
    !text.is_empty() && !text.contains(char::is_whitespace)
}

fn missing(message: &'static str) -> HostError {
    Error::new(ErrorCode::Credential, message).into()
}

/// One cluster operation with the admissions that it may use.
struct Operation<'a, 'c, E: Executor, A: Authority> {
    request: &'a Request,
    credentials: Option<&'a Credentials>,
    cluster: &'a Cluster<'c, E>,
    executor: &'a E,
    authority: &'a A,
    target: &'a ix_cluster::DeploymentContext,
}

impl<E: Executor, A: Authority> Operation<'_, '_, E, A> {
    #[implements(
        "FR-065-AC-5",
        "FR-123-AC-3",
        "FR-124-AC-1",
        "FR-125-AC-2",
        "FR-127-AC-2",
        "FR-128-AC-1",
        "FR-129-AC-2"
    )]
    fn perform(
        &self,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
        connector_removal: &mut dyn ConnectorReleaseRemover,
        events: &mut AppEvents,
    ) -> Result<ExitCode, HostError> {
        let config = ConfigStore::new(invocation_roots(args)?, &SETTINGS)?;
        let snapshot = config.snapshot("local", &process_env, &[])?;
        let settings = Settings::capture(&config, &snapshot)?;
        let state = StateStore::new(config.roots().user());
        let _lease = match self.request {
            Request::Status | Request::Down => None,
            _ => Some(self.cluster.lease()?),
        };
        let cluster = (
            "Cluster".to_owned(),
            self.cluster.target().name().to_owned(),
        );
        let tunnel = Tunnel::new(
            self.executor,
            (self.target.identity(), self.target.context()),
            &settings,
            &state,
            self.authority,
        );
        match self.request {
            Request::Up => {
                let credentials = self
                    .credentials
                    .ok_or_else(|| missing("No Cloudflare tunnel token is available."))?;
                render_start(output, cluster, &tunnel.up(credentials)?)
            }
            Request::Down => remove_connector(&tunnel, cluster, connector_removal, output),
            Request::Status => show_status(&tunnel, args.get_flag("json"), output, events),
            Request::Expose(selector, hostname) => expose(
                &tunnel,
                (selector, hostname.as_ref()),
                cluster,
                output,
                events,
            ),
            Request::Unexpose(selector) => unexpose(&tunnel, selector, cluster, output, events),
        }
    }
}

fn remove_connector(
    tunnel: &Tunnel<'_, impl Executor, impl Authority>,
    cluster: (String, String),
    connector_removal: &mut dyn ConnectorReleaseRemover,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let connector_removal = RefCell::new(connector_removal);
    let removal = tunnel.down_with(
        |release| connector_removal.borrow_mut().observe(release),
        |release, ()| connector_removal.borrow_mut().remove(release),
    )?;
    let summary = if removal.removed {
        "Removed platform/cloudflared. Exposures stay recorded."
    } else {
        "platform/cloudflared is not installed. Exposures stay recorded."
    };
    let code = render(
        output,
        "ix tunnel down",
        &[cluster],
        Completion::Success(summary),
    )?;
    if let Some(reason) = removal.deferred {
        let message = format!(
            "The connector credential Secret stays in the cluster: {}",
            deferral(reason)
        );
        output
            .terminal
            .diagnostic(Record::warning("tunnel_cleanup_deferred", &message))
            .map_err(HostError::OutputWrite)?;
    }
    Ok(code)
}

fn show_status(
    tunnel: &Tunnel<'_, impl Executor, impl Authority>,
    json: bool,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut AppEvents,
) -> Result<ExitCode, HostError> {
    let result = tunnel.status_with_events(events);
    let report = terminal_tunnel_report(events, TunnelOperation::Status, result.as_ref().err())?;
    let status = result?;
    if events.as_slice().len() != 1 || report.status.as_ref() != Some(&status) {
        return Err(HostError::InvalidInvocation(
            "Tunnel status terminal event disagrees with its result.",
        ));
    }
    render_status(output, &status, json)
}

fn expose(
    tunnel: &Tunnel<'_, impl Executor, impl Authority>,
    (selector, hostname): (&Selector, Option<&Hostname>),
    cluster: (String, String),
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut AppEvents,
) -> Result<ExitCode, HostError> {
    let result = tunnel.expose_with_events(selector, hostname.cloned(), events);
    let report = terminal_tunnel_report(events, TunnelOperation::Expose, result.as_ref().err())?;
    let exposed = result?;
    let outcome = match exposed.outcome {
        ExposeOutcome::Applied => TunnelOutcome::Applied,
        ExposeOutcome::Unchanged => TunnelOutcome::Unchanged,
    };
    if report.release.as_ref() != Some(&exposed.key)
        || report.exposure != Some(ExposureLifecycleState::Active)
        || report.host.as_deref() != Some(exposed.host.as_str())
        || report.outcome != Some(outcome)
        || !report.withdrawn_hosts.is_empty()
        || report.status.is_some()
    {
        return Err(HostError::InvalidInvocation(
            "Tunnel expose terminal event disagrees with its result.",
        ));
    }
    let summary = match exposed.outcome {
        ExposeOutcome::Applied => {
            "The release routes this host. Cloudflare DNS and edge routing are separate."
        }
        ExposeOutcome::Unchanged => "The release already routes this host.",
    };
    render(
        output,
        "ix tunnel expose",
        &[
            cluster,
            (
                exposed.host.to_string(),
                release_label(&exposed.key.namespace, exposed.key.name.as_str()),
            ),
        ],
        Completion::Success(summary),
    )
}

fn unexpose(
    tunnel: &Tunnel<'_, impl Executor, impl Authority>,
    selector: &Selector,
    cluster: (String, String),
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut AppEvents,
) -> Result<ExitCode, HostError> {
    let result = tunnel.unexpose_with_events(selector, events);
    let report = terminal_tunnel_report(events, TunnelOperation::Unexpose, result.as_ref().err())?;
    let removed = result?;
    let withdrawn_hosts = removed
        .hosts
        .iter()
        .map(|host| host.as_str().to_owned())
        .collect::<Vec<_>>();
    if report.release.as_ref() != Some(&removed.key)
        || report.outcome != Some(TunnelOutcome::Removed)
        || report.withdrawn_hosts != withdrawn_hosts
        || report.status.is_some()
    {
        return Err(HostError::InvalidInvocation(
            "Tunnel unexpose terminal event disagrees with its result.",
        ));
    }
    let label = release_label(&removed.key.namespace, removed.key.name.as_str());
    let hosts = removed
        .hosts
        .iter()
        .map(|host| (host.to_string(), label.clone()));
    let rows: Vec<_> = std::iter::once(cluster).chain(hosts).collect();
    render(
        output,
        "ix tunnel unexpose",
        &rows,
        Completion::Success("The tunnel exposure is removed."),
    )
}

/// Read exactly one final event and verify the stable operation outcome.
#[implements("FR-207-AC-1")]
fn terminal_tunnel_report<'a>(
    events: &'a AppEvents,
    operation: TunnelOperation,
    error: Option<&Error>,
) -> Result<&'a TunnelReport, HostError> {
    let Some(AppEvent::Tunnel(ix_tunnel::TunnelEvent::Finished(report))) = events.as_slice().last()
    else {
        return Err(HostError::InvalidInvocation(
            "Tunnel operation did not emit a terminal event.",
        ));
    };
    let terminal_count = events
        .as_slice()
        .iter()
        .filter(|event| matches!(event, AppEvent::Tunnel(ix_tunnel::TunnelEvent::Finished(_))))
        .count();
    let expected_error = error.map(|error| error.code().as_str());
    if terminal_count != 1
        || report.operation != operation
        || report.error.as_deref() != expected_error
    {
        return Err(HostError::InvalidInvocation(
            "Tunnel terminal event disagrees with its operation result.",
        ));
    }
    Ok(report)
}

trait ConnectorReleaseRemover {
    fn observe(&mut self, release: &ix_tunnel::InstalledRelease) -> Result<(), Error>;

    fn remove(&mut self, release: &ix_tunnel::InstalledRelease) -> Result<(), Error>;
}

struct GuardedConnectorRemoval<'a, 'c, E: Executor + Sync> {
    cluster: &'a Cluster<'c, E>,
    executor: &'a E,
    target: &'a ix_cluster::DeploymentContext,
    guard: Option<ix_cluster::DeploymentGuard<'a>>,
    expected: Option<TunnelRevision>,
}

impl<'a, 'c, E: Executor + Sync> GuardedConnectorRemoval<'a, 'c, E> {
    const fn new(
        cluster: &'a Cluster<'c, E>,
        executor: &'a E,
        target: &'a ix_cluster::DeploymentContext,
    ) -> Self {
        Self {
            cluster,
            executor,
            target,
            guard: None,
            expected: None,
        }
    }

    fn session<'s>(
        &'s self,
        api: &'s dyn ix_cluster::KubernetesApi,
        credentials: &'s mut NoDeploymentCredentials,
        progress: &'s mut QuietDeploymentProgress,
    ) -> Result<LiveSession<'s, 'c, E>, Error> {
        let guard = self.guard.as_ref().ok_or_else(|| {
            Error::new(
                ErrorCode::Unresolved,
                "The connector deployment guard is unavailable.",
            )
        })?;
        Ok(LiveSession::new(
            LiveParts {
                executor: self.executor,
                cluster: self.cluster,
                guard,
                api,
                credentials,
                progress,
                receipts: None,
                certificate_hosts: None,
                certificate_timeout: Duration::ZERO,
            },
            LiveOptions {
                watchers: NonZeroUsize::MIN,
                rollout: Duration::ZERO,
            },
        ))
    }

    fn ensure_guard(&mut self) -> Result<(), Error> {
        if self.guard.is_none() {
            self.guard = Some(
                self.cluster
                    .guard_deployment(self.target)
                    .map_err(Error::from)?,
            );
        }
        Ok(())
    }
}

impl<E: Executor + Sync> ConnectorReleaseRemover for GuardedConnectorRemoval<'_, '_, E> {
    fn observe(&mut self, release: &ix_tunnel::InstalledRelease) -> Result<(), Error> {
        if self.expected.is_some() {
            return Err(Error::new(
                ErrorCode::Unresolved,
                "A connector revision is already awaiting removal.",
            ));
        }
        self.ensure_guard()?;
        let guard = self.guard.as_ref().ok_or_else(|| {
            Error::new(
                ErrorCode::Unresolved,
                "The connector deployment guard is unavailable.",
            )
        })?;
        let api = guard.context().api().map_err(Error::from)?;
        let mut credentials = NoDeploymentCredentials;
        let mut progress = QuietDeploymentProgress;
        let expected = {
            let session = self.session(&api, &mut credentials, &mut progress)?;
            guarded_connector_revision(&session, release)?
        };
        self.expected = Some(expected);
        Ok(())
    }

    fn remove(&mut self, _: &ix_tunnel::InstalledRelease) -> Result<(), Error> {
        self.ensure_guard()?;
        let expected = self.expected.take().ok_or_else(|| {
            Error::new(
                ErrorCode::Unresolved,
                "The observed connector revision is unavailable.",
            )
        })?;
        let guard = self.guard.as_ref().ok_or_else(|| {
            Error::new(
                ErrorCode::Unresolved,
                "The connector deployment guard is unavailable.",
            )
        })?;
        let api = guard.context().api().map_err(Error::from)?;
        let mut credentials = NoDeploymentCredentials;
        let mut progress = QuietDeploymentProgress;
        let mut session = self.session(&api, &mut credentials, &mut progress)?;
        let key = connector_key()?;
        session
            .remove_tunnel_release(&key, &expected)
            .map(|_| ())
            .map_err(deployment_error)
    }
}

struct NoDeploymentCredentials;

impl CredentialSource for NoDeploymentCredentials {
    fn environment(&mut self, _: &str) -> Result<Option<SecretValue>, DeployError> {
        Ok(None)
    }

    fn prompt(&mut self, _: &str) -> Result<Option<SecretValue>, DeployError> {
        Ok(None)
    }

    fn registry_token(&mut self) -> Result<Option<SecretValue>, DeployError> {
        Ok(None)
    }
}

struct QuietDeploymentProgress;

impl DeployProgress for QuietDeploymentProgress {
    fn event(&mut self, _: DeployEvent) {}
}

fn guarded_connector_revision<E: Executor + Sync>(
    session: &LiveSession<'_, '_, E>,
    release: &ix_tunnel::InstalledRelease,
) -> Result<TunnelRevision, Error> {
    let version = release
        .chart
        .strip_prefix("cloudflared-")
        .filter(|version| !version.is_empty())
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Unadmitted,
                "The connector chart is not admitted.",
            )
        })?;
    let key = connector_key()?;
    session
        .observe_tunnel_revision(&key, release.revision, "cloudflared", version)
        .map_err(deployment_error)
}

fn connector_key() -> Result<ReleaseKey, Error> {
    let name = ReleaseName::try_new("cloudflared").map_err(deployment_error)?;
    let namespace = Namespace::try_new("platform")
        .map_err(|_| Error::new(ErrorCode::Invalid, "The connector namespace is invalid."))?;
    Ok(ReleaseKey::new(name, namespace))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "call sites pass this function to `map_err`"
)]
fn deployment_error(error: DeployError) -> Error {
    let code = match error.code() {
        DeployErrorCode::Invalid => ErrorCode::Invalid,
        DeployErrorCode::Conflict => ErrorCode::Conflict,
        DeployErrorCode::Unavailable => ErrorCode::Unadmitted,
        DeployErrorCode::Indeterminate => ErrorCode::Unresolved,
        DeployErrorCode::Interrupted => ErrorCode::Interrupted,
        DeployErrorCode::Provider => ErrorCode::Provider,
    };
    Error::new(code, error.to_string())
}

fn release_label(namespace: &Namespace, name: &str) -> String {
    format!("{}/{name}", namespace.as_str())
}

const fn deferral(reason: DeferredCleanup) -> &'static str {
    match reason {
        DeferredCleanup::Unfenced => {
            "Kubernetes cannot exclude new users of the Secret during its deletion."
        }
        DeferredCleanup::InUse => "a workload still references it.",
        DeferredCleanup::Changed => "it changed since IX recorded it.",
    }
}

fn render(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    title: &str,
    rows: &[(String, String)],
    completion: Completion<'_>,
) -> Result<ExitCode, HostError> {
    let failed =
        matches!(completion, Completion::Diagnostic(record) if record.severity == Severity::Error);
    let rows: Vec<_> = rows
        .iter()
        .map(|(name, detail)| ListingRow::Item(name, Some(detail)))
        .collect();
    let status = if failed {
        FrameStatus::Failed
    } else {
        FrameStatus::Passed
    };
    let text = output
        .renderer
        .listing(title, status, &[], &rows, Some(completion));
    let code = write_output(output.stdout, text.as_bytes())?;
    Ok(if failed { ExitCode::FAILURE } else { code })
}

fn describe(outcome: &RowOutcome) -> String {
    match outcome {
        RowOutcome::Healthy(host) => format!("serves {host}"),
        RowOutcome::Applied(host) => format!("updated, serves {host}"),
        RowOutcome::Removed => "removal complete".to_owned(),
        RowOutcome::Skipped(reason) => format!("skipped: {reason}"),
        RowOutcome::Pending(observed) => format!(
            "pending: {}",
            match observed {
                Classification::Prior => {
                    "the earlier route is in place. Repeat `ix tunnel expose` or `unexpose`."
                }
                Classification::Proposed => {
                    "the requested route is in place. Repeat `ix tunnel expose` to confirm it."
                }
                Classification::Mixed => "the observed route matches neither recorded state.",
            }
        ),
        RowOutcome::Failed(error) => format!("failed: {error}"),
    }
}

fn row_name(row: &ReconcileRow) -> String {
    match &row.namespace {
        Some(namespace) => release_label(namespace, &row.name),
        None => row.name.clone(),
    }
}

#[implements("FR-129-AC-2")]
fn render_start(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    cluster: (String, String),
    report: &StartReport,
) -> Result<ExitCode, HostError> {
    let exposures = report
        .rows
        .iter()
        .map(|row| (row_name(row), describe(&row.outcome)));
    let rows: Vec<_> = std::iter::once(cluster).chain(exposures).collect();
    let completion = if report.is_incomplete() {
        Completion::Diagnostic(Record::error(
            "tunnel_incomplete",
            "The connector is ready, but some exposures were not reconciled.",
        ))
    } else {
        Completion::Success(match report.connector {
            ConnectorOutcome::Reconciled => {
                "The connector workload is ready. Its Cloudflare connection was not checked."
            }
            ConnectorOutcome::Retained => {
                "The connector workload was already ready. Its Cloudflare connection was not checked."
            }
        })
    };
    render(output, "ix tunnel up", &rows, completion)
}

#[implements(
    "FR-125-AC-1",
    "FR-125-AC-2",
    "FR-212-AC-1",
    "FR-212-AC-2",
    "FR-212-AC-3",
    "FR-212-AC-4"
)]
fn render_status(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    report: &StatusReport,
    json: bool,
) -> Result<ExitCode, HostError> {
    if json {
        let encoded =
            ix_cli_kit::json::encode_canonical(report, false).map_err(HostError::OutputEncoding)?;
        output
            .stdout
            .write_all(encoded.as_bytes())
            .and_then(|()| output.stdout.write_all(b"\n"))
            .map_err(HostError::OutputWrite)?;
        return Ok(if matches!(report.summary, StatusSummary::Error { .. }) {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }
    let workload = match report.workload {
        Workload::Absent => "no workload",
        Workload::Progressing => "not ready",
        Workload::Ready => "ready",
        Workload::Failed => "rollout failed",
    };
    let installed = if report.installed {
        "installed"
    } else {
        "not installed"
    };
    let mut rows = vec![(
        "platform/cloudflared".to_owned(),
        format!("{installed}, {workload}"),
    )];
    rows.extend(report.hosts.iter().map(|host| {
        let basis = if host.managed {
            "observed"
        } else {
            "observed, from an unresolved legacy entry"
        };
        (host.host.clone(), format!("{} ({basis})", host.release))
    }));
    rows.extend(report.pending.iter().map(|pending| {
        let kind = match pending.kind {
            PendingKind::Application => "exposure change pending",
            PendingKind::Removal => "removal pending",
        };
        (pending.release.clone(), kind.to_owned())
    }));
    rows.extend(report.exposures.iter().map(|exposure| {
        (
            exposure.release.clone(),
            exposure_detail(&exposure.exposure),
        )
    }));
    rows.extend(report.unresolved_legacy.iter().map(|name| {
        (
            name.clone(),
            "legacy entry without a cluster or namespace".to_owned(),
        )
    }));
    if report.deferred_credential {
        rows.push((
            "connector credential".to_owned(),
            "cleanup pending".to_owned(),
        ));
    }
    if report.replaced_instance_records > 0 {
        rows.push((
            "replaced cluster instance".to_owned(),
            format!(
                "{} exposure record(s) retained",
                report.replaced_instance_records
            ),
        ));
    }
    render(
        output,
        "ix tunnel status",
        &rows,
        status_completion(&report.summary),
    )
}

fn exposure_detail(state: &ExposureState) -> String {
    match state {
        ExposureState::Proven => "active and proven".to_owned(),
        ExposureState::Drifted {
            missing_hosts,
            values_match,
        } => {
            let hosts = if missing_hosts.is_empty() {
                "no missing host".to_owned()
            } else {
                format!("missing {}", missing_hosts.join(", "))
            };
            format!(
                "drifted: {hosts}; release values {}",
                if *values_match { "match" } else { "differ" }
            )
        }
        ExposureState::Pending { kind } => match kind {
            PendingKind::Application => "application exposure pending".to_owned(),
            PendingKind::Removal => "exposure removal pending".to_owned(),
        },
        ExposureState::Unknown { reason } => match reason {
            ExposureUnknownReason::ReleaseValues => {
                "unknown: release values could not be read or decoded".to_owned()
            }
            ExposureUnknownReason::Ingress => {
                "unknown: Ingress could not be read or decoded".to_owned()
            }
        },
    }
}

fn status_completion(summary: &StatusSummary) -> Completion<'static> {
    match summary {
        StatusSummary::Success => Completion::Success("The connector and exposures are ready."),
        StatusSummary::Warning { code } if code == "tunnel_exposure_unproven" => {
            Completion::Diagnostic(Record::warning(
                "tunnel_exposure_unproven",
                "One or more recorded exposures are not proven.",
            ))
        }
        StatusSummary::Warning { .. } => Completion::Diagnostic(Record::warning(
            "tunnel_not_ready",
            "The connector workload is not ready.",
        )),
        StatusSummary::Error { .. } => Completion::Diagnostic(Record::error(
            "tunnel_exposure_unknown",
            "One or more recorded exposures could not be read or decoded.",
        )),
    }
}

/// Reconciliation after a cluster start that never prompts.
pub(crate) struct AutoStart<'a, E: Executor, A: Authority> {
    roots: ConfigRoots,
    executor: &'a E,
    authority: A,
    /// Silent lookup, reached only with an admitted chart.
    credentials: &'a dyn Fn(&ConnectorChart) -> Result<Credentials, HostError>,
}

impl<'a, E: Executor> AutoStart<'a, E, ProfileAuthority> {
    /// Compose the hook with the admissions of this distribution.
    pub(crate) fn new(
        roots: ConfigRoots,
        executor: &'a E,
        credentials: &'a dyn Fn(&ConnectorChart) -> Result<Credentials, HostError>,
    ) -> Self {
        Self {
            authority: distribution(&roots),
            roots,
            executor,
            credentials,
        }
    }
}

/// Look the start credentials up in the selected stores without a prompt.
pub(crate) fn stored_credentials(
    args: &ArgMatches,
    chart: &ConnectorChart,
) -> Result<Credentials, HostError> {
    let session = invocation_session(args)?;
    Vault {
        session: &session,
        registry_override: &legacy_ghcr_value,
    }
    .silent_credentials(chart)
}

impl<E: Executor, A: Authority> AutoStart<'_, E, A> {
    fn start(&self, identity: &ClusterIdentity, context: &Context) -> Result<(), HostError> {
        let chart = self.authority.connector_chart()?;
        context.require_inline_auth()?;
        let credentials = (self.credentials)(&chart)?;
        let config = ConfigStore::new(self.roots.clone(), &SETTINGS)?;
        let snapshot = config.snapshot("local", &process_env, &[])?;
        let settings = Settings::capture(&config, &snapshot)?;
        let state = StateStore::new(config.roots().user());
        let report = Tunnel::new(
            self.executor,
            (identity, context),
            &settings,
            &state,
            &self.authority,
        )
        .up(&credentials)?;
        if report.is_incomplete() {
            let rows: Vec<_> = report
                .rows
                .iter()
                .filter(|row| matches!(row.outcome, RowOutcome::Failed(_) | RowOutcome::Pending(_)))
                .map(|row| format!("{} {}", row_name(row), describe(&row.outcome)))
                .collect();
            return Err(Error::new(
                ErrorCode::Failed,
                format!("Some exposures were not reconciled: {}", rows.join(" ")),
            )
            .into());
        }
        Ok(())
    }
}

impl<E: Executor, A: Authority> TunnelHook for AutoStart<'_, E, A> {
    #[implements("FR-055-AC-7", "FR-129-AC-1")]
    fn reconcile(
        &mut self,
        identity: &ClusterIdentity,
        context: &Context,
    ) -> Result<(), ix_cluster::Error> {
        self.start(identity, context).map_err(|error| {
            let code = if error.is_interrupted() {
                ix_cluster::ErrorCode::Interrupted
            } else {
                ix_cluster::ErrorCode::Unavailable
            };
            ix_cluster::Error::new(code, error.to_string())
        })
    }
}
