// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Live deployment under one cluster guard (FR-109 through FR-113 and FR-162).

use std::cell::RefCell;
use std::env;
use std::ffi::OsString;
use std::io::Write;
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::streams::Record;
use ix_cluster::{Cluster, Context, ErrorCode, Executor, KubernetesApi, RefreshMode};
use ix_deploy::{
    ApplyReport, DeployError, Helm, LiveOptions, LiveParts, LiveSession, Outcome, Plan,
};
use ix_discovery::{AuthorizedCharts, ChartSource, Ghcr, PublicChartSource};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use ix_ui::{Completion, FrameStatus};

use super::catalog::RegistryTokens;
use super::progress::{Console, Credentials, Events};
use super::{Inputs, Selected, connect, unavailable};
use crate::cluster::{certificate_timeout, has_prompt, positive_seconds};
use crate::config::process_env;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::secrets::{invocation_session, legacy_ghcr_value};

type OpenApi<'a> = dyn Fn(&Context) -> Result<Box<dyn KubernetesApi>, ix_cluster::Error> + 'a;

/// Providers of one live operation.
pub(super) struct Providers<'a, 'c, E: Executor> {
    pub(super) executor: &'a E,
    pub(super) cluster: &'a Cluster<'c, E>,
    /// Open the Kubernetes API of a verified context.
    pub(super) api: &'a OpenApi<'a>,
    pub(super) environment: &'a dyn Fn(&str) -> Option<OsString>,
    pub(super) token: &'a dyn Fn() -> Result<Option<SecretValue>, DeployError>,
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

/// Open the Kubernetes API of a verified context with its inline authority.
pub(super) fn open_api(context: &Context) -> Result<Box<dyn KubernetesApi>, ix_cluster::Error> {
    Ok(Box::new(context.api()?))
}

#[implements("FR-162-AC-6", "FR-162-AC-7")]
pub(super) fn run(
    inputs: &Inputs,
    selected: &Selected<'_>,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let request = Request {
        certificates: certificate_timeout()?,
        options: options(inputs.watchers)?,
        continue_on_error: args.get_flag("continue-on-error"),
        json: args.get_flag("json"),
    };
    let session = invocation_session(args)?;
    let tokens = RegistryTokens {
        session: &session,
        compatible: legacy_ghcr_value,
    };
    let charts = AuthorizedCharts::new(Ghcr::new(&tokens)?);
    connect(|executor, cluster| {
        let providers = Providers {
            executor,
            cluster,
            api: &open_api,
            environment: &process_env,
            token: &|| {
                tokens.token().map_err(|error| {
                    unavailable(format!("The registry token cannot be read: {error}"))
                })
            },
            interactive: has_prompt(args) && output.terminal.interactive(),
        };
        deploy(&providers, inputs, selected, &charts, &request, output)
    })
}

/// Bounds and presentation of one deployment.
pub(super) struct Request {
    pub(super) certificates: Duration,
    pub(super) options: LiveOptions,
    pub(super) continue_on_error: bool,
    pub(super) json: bool,
}

/// Plan, apply and report the selected releases on one bound cluster.
#[implements(
    "FR-105-AC-1",
    "FR-109-AC-2",
    "FR-111-AC-1",
    "FR-162-AC-1",
    "FR-162-AC-3"
)]
pub(super) fn deploy<E: Executor + Sync>(
    providers: &Providers<'_, '_, E>,
    inputs: &Inputs,
    selected: &Selected<'_>,
    charts: &(impl ChartSource + PublicChartSource),
    request: &Request,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let (executor, cluster) = (providers.executor, providers.cluster);
    let bound = cluster.deployment_context()?;
    let plan = if selected.from_source {
        inputs.source_plan(selected, bound.identity())?
    } else {
        inputs.live_plan(selected, bound.identity(), charts)?
    };
    let helm = Helm::new(executor);
    let plan = helm.resolve_dependencies(plan)?;
    refresh_certificates(cluster, inputs, request.certificates, output)?;
    let guard = cluster.guard_deployment(&bound)?;
    let api = (providers.api)(guard.context())?;
    let plan = helm.prepare_apply(&*api, plan)?;
    let console = RefCell::new(Console::deployment(
        output.terminal.progress(),
        format!("ix local up · {}", selected.names.join(", ")),
        preflight(&plan)?,
        &plan,
    )?);
    let applied = {
        let mut credentials = Credentials {
            console: &console,
            interactive: providers.interactive,
            environment: providers.environment,
            token: providers.token,
        };
        let mut progress = Events(&console);
        let mut session = LiveSession::new(
            LiveParts {
                executor,
                cluster,
                guard: &guard,
                api: &*api,
                credentials: &mut credentials,
                progress: &mut progress,
            },
            request.options,
        );
        plan.apply(&mut session, request.continue_on_error)
    };
    let console = console.into_inner();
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
    let summary = if failed == 0 {
        format!("Deployed {} release(s).", reports.len())
    } else {
        format!(
            "{failed} of {} release(s) did not converge. Run the same command again to continue.",
            reports.len()
        )
    };
    if failed == 0 {
        console.finish(FrameStatus::Passed, Some(Completion::Success(&summary)));
    } else {
        let record = Record::error("deploy_incomplete", &summary);
        console.finish(FrameStatus::Failed, Some(Completion::Diagnostic(record)));
    }
    let text = if request.json {
        let mut json = ix_cli_kit::json::encode_canonical(&reports, false)
            .map_err(HostError::OutputEncoding)?;
        json.push('\n');
        json
    } else {
        report(&plan, &reports, inputs, output)
    };
    write_output(output.stdout, text.as_bytes())?;
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else if executor.check_cancelled().is_err() {
        ExitCode::from(130)
    } else {
        ExitCode::from(1)
    })
}

/// Reconcile uncovered certificates. Only an interruption ends the deployment.
fn refresh_certificates<E: Executor>(
    cluster: &Cluster<'_, E>,
    inputs: &Inputs,
    timeout: Duration,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<(), HostError> {
    match cluster.refresh(RefreshMode::IfNeeded, &inputs.hosts, timeout) {
        Ok(_) => Ok(()),
        Err(error) if error.code() == ErrorCode::Interrupted => Err(error.into()),
        Err(error) => output
            .terminal
            .diagnostic(Record::warning(
                "cluster_certificates",
                &format!("The cluster certificates are not verified: {error}"),
            ))
            .map_err(HostError::OutputWrite),
    }
}

fn preflight(plan: &Plan) -> Result<Vec<String>, DeployError> {
    let mut lines = Vec::new();
    for row in plan.preview(None)? {
        lines.push(format!("Chart: {}", row.provenance));
        lines.extend(
            row.site_path
                .map(|path| format!("Site values: {}", path.display())),
        );
    }
    Ok(lines)
}

#[implements("FR-162-AC-3")]
fn report(
    plan: &Plan,
    reports: &[ApplyReport],
    inputs: &Inputs,
    output: &InvocationOutput<'_, '_, impl Write, impl Write>,
) -> String {
    let mut text = String::new();
    let mut addresses = Vec::new();
    for (release, report) in plan.releases().iter().zip(reports) {
        text.push_str(&format!("{report}\n"));
        if !matches!(report.outcome, Outcome::Converged | Outcome::Unchanged) {
            continue;
        }
        for address in release
            .scope()
            .map(|scope| scope.addresses())
            .unwrap_or_default()
        {
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
    }
    let urls = addresses.iter().map(String::as_str).collect::<Vec<_>>();
    let hosts = inputs.hosts.iter().map(String::as_str).collect::<Vec<_>>();
    text.push_str(&output.renderer.ingress(&urls, &hosts));
    text
}
