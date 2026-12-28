// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Live deployment under one cluster guard (FR-109 through FR-113 and FR-162).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write;
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::streams::Record;
use ix_cluster::{Cluster, DeploymentContext, DeploymentGuard, Executor, Program, ReleaseState};
use ix_deploy::{
    ApplyReport, DeployError, DeployEvent, Helm, LiveOptions, LiveParts, LiveSession,
    ModuleReceipts, Outcome, Plan,
};
use ix_discovery::{ChartSource, PublicChartSource};
use ix_lifecycle::EventSink;
use ix_marketplace::lifecycle::{CanonicalAdmission, Installer};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use ix_ui::{Completion, FrameStatus, Renderer};

use super::catalog::RegistryTokens;
use super::exposure::{Exposures, Routes, TunnelRoutes};
use super::progress::{Console, Credentials, Events};
use super::{Inputs, Selected, Systems, unavailable, with_installer};
use crate::cluster::{certificate_timeout, has_prompt, positive_seconds};
use crate::config::process_env;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::identity::OpenApi;
use crate::secrets::{invocation_session, legacy_ghcr_value};

/// Providers of one live operation.
pub(super) struct Providers<'a, 'c, E: Executor> {
    pub(super) executor: &'a E,
    pub(super) cluster: &'a Cluster<'c, E>,
    /// Open the Kubernetes API of a verified context.
    pub(super) api: &'a OpenApi<'a>,
    pub(super) environment: &'a dyn Fn(&str) -> Option<OsString>,
    pub(super) token: &'a dyn Fn() -> Result<Option<SecretValue>, DeployError>,
    /// Lifecycle of the scope that supplies a selected module.
    pub(super) installer: Option<&'a Installer<'a, CanonicalAdmission>>,
    /// Whether an operator can answer a question.
    pub(super) interactive: bool,
}

/// Limits from the environment and the settings of one invocation.
pub(super) fn options(watchers: NonZeroUsize) -> Result<LiveOptions, HostError> {
    Ok(LiveOptions {
        watchers,
        rollout: positive_seconds("IX_ROLLOUT_TIMEOUT_SECONDS", 300)?,
    })
}

/// Deploy the selection and return the exit status with one report for each release.
#[implements("FR-162-AC-6", "FR-162-AC-7")]
pub(super) fn run(
    systems: &impl Systems,
    inputs: &Inputs,
    selected: &Selected<'_>,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<(ExitCode, Vec<ApplyReport>), HostError> {
    let request = Request {
        certificates: certificate_timeout()?,
        options: options(inputs.watchers)?,
        continue_on_error: args.get_flag("continue-on-error"),
        presentation: Presentation::up(args),
    };
    let session = invocation_session(args)?;
    let tokens = RegistryTokens::new(&session, legacy_ghcr_value);
    let charts = systems.charts(&tokens)?;
    let authority = crate::tunnel::distribution(&inputs.roots);
    let mut start = |installer: Option<&Installer<'_, CanonicalAdmission>>| {
        systems.on_cluster(|executor, cluster| {
            executor.obtain(Program::Helm)?;
            let providers = Providers {
                executor,
                cluster,
                api: &|context| systems.api(context),
                environment: &process_env,
                token: &|| {
                    tokens.token().map_err(|error| {
                        unavailable(format!("The registry token cannot be read: {error}"))
                    })
                },
                installer,
                interactive: has_prompt(args) && output.terminal.interactive(),
            };
            let routes = TunnelRoutes {
                executor,
                roots: &inputs.roots,
                authority: &authority,
            };
            deploy(
                (&providers, &routes),
                inputs,
                selected,
                &charts,
                &request,
                output,
                events,
            )
        })
    };
    if selected.module.is_some() {
        with_installer(args, &inputs.roots, |installer| start(Some(installer)))
    } else {
        start(None)
    }
}

/// Init owns its final report. Up emits either a text result or machine-readable outcomes.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Presentation {
    Init,
    Text,
    Json,
}

impl Presentation {
    pub(super) fn up(args: &ArgMatches) -> Self {
        if args.get_flag("json") {
            Self::Json
        } else {
            Self::Text
        }
    }
}

/// Bounds and presentation of one deployment.
pub(super) struct Request {
    pub(super) certificates: Duration,
    pub(super) options: LiveOptions,
    pub(super) continue_on_error: bool,
    pub(super) presentation: Presentation,
}

/// Plan, apply and report the selected releases on one bound cluster.
#[implements(
    "FR-046-AC-7",
    "FR-105-AC-1",
    "FR-109-AC-2",
    "FR-129-AC-3",
    "FR-162-AC-3",
    "FR-162-AC-8",
    "FR-19490-AC-3"
)]
pub(super) fn deploy<E: Executor + Sync>(
    (providers, routes): (&Providers<'_, '_, E>, &impl Routes),
    inputs: &Inputs,
    selected: &Selected<'_>,
    charts: &(impl ChartSource + PublicChartSource),
    request: &Request,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<(ExitCode, Vec<ApplyReport>), HostError> {
    let (executor, cluster) = (providers.executor, providers.cluster);
    let bound = cluster.deployment_context()?;
    let inputs = &inputs.on_ports(bound.published_ports());
    let plan = if let Some(module) = &selected.module {
        let installer = providers.installer.ok_or_else(|| {
            unavailable("The module lifecycle of the selected scope is unavailable.")
        })?;
        inputs.module_plan(selected, bound.identity().to_string(), module, installer)?
    } else if selected.from_source {
        inputs.source_plan(selected, bound.identity().to_string())?
    } else {
        inputs.live_plan(selected, bound.identity().to_string(), charts)?
    };
    let plan = Helm::new(executor).resolve_dependencies(plan)?;
    // Capture the prepared inputs before Helm can mutate the cluster. Reports
    // identify releases by key, independent of the order in which they finish.
    let mut site_files = BTreeMap::new();
    if request.presentation == Presentation::Text {
        for row in plan.preview(None)? {
            if let Some(path) = row.site_path {
                site_files.insert(row.key, path);
            }
        }
    }
    let guard = cluster.guard_deployment(&bound)?;
    let title = format!("ix local up · {}", selected.title());
    let Converged {
        plan,
        reports,
        mut complete,
    } = converge(
        (providers, routes),
        &guard,
        Change {
            plan,
            certificate_hosts: (!bound.target().is_k3d()).then_some(&inputs.hosts),
            title,
        },
        request,
        output,
        events,
    )?;
    let mut text = if request.presentation == Presentation::Json {
        let mut json = ix_cli_kit::json::encode_canonical(&reports, false)
            .map_err(HostError::OutputEncoding)?;
        json.push('\n');
        json
    } else {
        // Several source children can share one site file. Report it only for a
        // confirmed release, outside the progress frame that redraws on a TTY.
        let sites = reports
            .iter()
            .filter(|report| report.outcome.succeeded())
            .filter_map(|report| site_files.get(&report.key))
            .collect::<BTreeSet<_>>();
        let mut result = String::new();
        for path in sites {
            let _ = writeln!(result, "Site values: {}", path.display());
        }
        result.push_str(&report(&plan, &reports, inputs, &bound, output.renderer));
        result
    };
    if complete && selected.expose {
        for release in plan.releases() {
            match routes.expose(&bound, release.key()) {
                Ok(host) if request.presentation == Presentation::Json => drop(host),
                Ok(host) => {
                    let _ = writeln!(
                        text,
                        "The tunnel routes https://{host}. Cloudflare DNS and edge routing are separate."
                    );
                }
                Err(error) => {
                    complete = false;
                    let message = format!("The release is deployed but not exposed: {error}");
                    warn(output, Record::error(error.code().as_str(), &message))?;
                }
            }
        }
    }
    write_output(output.stdout, text.as_bytes())?;
    let exit = if complete {
        ExitCode::SUCCESS
    } else if executor.check_cancelled().is_err() {
        ExitCode::from(130)
    } else {
        ExitCode::from(1)
    };
    Ok((exit, reports))
}

/// One planned change of a cluster and how it is shown.
pub(super) struct Change<'a> {
    pub(super) plan: Plan,
    /// Hosts that the local certificate must cover.
    pub(super) certificate_hosts: Option<&'a [String]>,
    pub(super) title: String,
}

/// Observed result of one applied plan.
pub(super) struct Converged {
    pub(super) plan: Plan,
    pub(super) reports: Vec<ApplyReport>,
    /// Whether every release converged and every recorded exposure is confirmed.
    pub(super) complete: bool,
}

/// Apply a plan under the guard and keep the recorded exposures of its releases.
#[implements("FR-109-AC-1", "FR-129-AC-3")]
pub(super) fn converge<E: Executor + Sync>(
    (providers, routes): (&Providers<'_, '_, E>, &impl Routes),
    guard: &DeploymentGuard<'_>,
    mut change: Change<'_>,
    request: &Request,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<Converged, HostError> {
    let mut exposures = Exposures::new(routes, guard.deployment());
    let applied = exposures
        .prepare(&mut change.plan)
        .and_then(|()| apply(providers, guard, change, request, output, events));
    let unconfirmed = exposures.finish(applied.as_ref().ok().map(|(_, reports)| &**reports));
    for (key, error) in &unconfirmed {
        let message = format!(
            "The tunnel exposure of {}/{} is not confirmed: {error}",
            key.namespace(),
            key.name().as_str()
        );
        warn(output, Record::error(error.code().as_str(), &message))?;
    }
    let (plan, reports) = applied?;
    let complete =
        unconfirmed.is_empty() && reports.iter().all(|report| report.outcome.succeeded());
    Ok(Converged {
        plan,
        reports,
        complete,
    })
}

fn warn(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    record: Record<'_>,
) -> Result<(), HostError> {
    output
        .terminal
        .diagnostic(record)
        .map_err(HostError::OutputWrite)
}

/// Verify the render of every release, then apply them with live progress.
#[implements("FR-111-AC-1", "FR-162-AC-1")]
fn apply<E: Executor + Sync>(
    providers: &Providers<'_, '_, E>,
    guard: &DeploymentGuard<'_>,
    change: Change<'_>,
    request: &Request,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<(Plan, Vec<ApplyReport>), HostError> {
    let Change {
        plan,
        certificate_hosts,
        title,
    } = change;
    let api = (providers.api)(guard.context())?;
    let plan = Helm::new(providers.executor).prepare_apply(&*api, plan)?;
    let console = RefCell::new(Console::deployment(
        output.terminal.progress(),
        title,
        preflight(&plan, request.presentation)?,
        &plan,
    )?);
    let applied = {
        let mut credentials = Credentials {
            console: &console,
            interactive: providers.interactive,
            environment: providers.environment,
            token: providers.token,
        };
        let mut progress = Events::new(&console, Some(events));
        let mut session = LiveSession::new(
            LiveParts {
                executor: providers.executor,
                cluster: providers.cluster,
                guard,
                api: &*api,
                credentials: &mut credentials,
                progress: &mut progress,
                receipts: providers
                    .installer
                    .map(|installer| installer as &dyn ModuleReceipts),
                certificate_hosts,
                certificate_timeout: request.certificates,
            },
            request.options,
        );
        let applied = plan.apply(&mut session, request.continue_on_error);
        (applied, session.take_certificate_warning())
    };
    let (applied, certificate_warning) = applied;
    let mut console = console.into_inner();
    if let Some(error) = certificate_warning {
        console
            .certificate_warning(&error)
            .map_err(HostError::OutputWrite)?;
    }
    let reports = match applied {
        Ok(reports) => reports,
        Err(error) => {
            console.finish(FrameStatus::Failed, None);
            return Err(error.into());
        }
    };
    let failed = reports
        .iter()
        .filter(|report| !report.outcome.succeeded())
        .count();
    if failed == 0 {
        let summary = format!("Deployed {} release(s).", reports.len());
        console.finish(FrameStatus::Passed, Some(Completion::Success(&summary)));
    } else {
        // A repeated command cannot recover a release whose state is not known.
        let next = if reports
            .iter()
            .any(|report| matches!(report.state, ReleaseState::Unknown { .. }))
        {
            "Read the report of each release before you run the command again."
        } else {
            "Run the same command again to continue."
        };
        let summary = format!(
            "{failed} of {} release(s) did not converge. {next}",
            reports.len()
        );
        let record = Record::error("deploy_incomplete", &summary);
        console.finish(FrameStatus::Failed, Some(Completion::Diagnostic(record)));
    }
    Ok((plan, reports))
}

fn preflight(plan: &Plan, presentation: Presentation) -> Result<Vec<String>, DeployError> {
    let mut lines = Vec::new();
    for row in plan.preview(None)? {
        lines.push(format!("Chart: {}", row.provenance));
        if presentation == Presentation::Init
            && let Some(path) = row.site_path
        {
            lines.push(format!("Site values: {}", path.display()));
        }
    }
    Ok(lines)
}

#[implements("FR-162-AC-3", "FR-162-AC-9", "FR-065-AC-5")]
pub(super) fn report(
    plan: &Plan,
    reports: &[ApplyReport],
    inputs: &Inputs,
    bound: &DeploymentContext,
    renderer: Renderer,
) -> String {
    let mut text = String::new();
    let mut addresses = Vec::new();
    for (release, report) in plan.releases().iter().zip(reports) {
        let _ = writeln!(text, "{report}");
        if !matches!(report.outcome, Outcome::Converged | Outcome::Unchanged) {
            continue;
        }
        for address in release
            .scope()
            .map(|scope| scope.addresses(bound.published_ports()))
            .unwrap_or_default()
        {
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
    }
    let urls = addresses.iter().map(String::as_str).collect::<Vec<_>>();
    let hosts = inputs.hosts.iter().map(String::as_str).collect::<Vec<_>>();
    text.push_str(&renderer.ingress(&urls, &hosts));
    let _ = writeln!(text, "Cluster: {}", bound.target().name());
    text
}
