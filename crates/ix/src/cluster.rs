// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Transport and presentation for the first-party local cluster commands.

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal as _, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::{DiagnosticsFormat, Record};
use ix_cluster::{
    Cluster, ClusterState, DownReport, Environment, Error, ErrorCode, Executor, Health,
    LocalReport, Power, PowerFailure, PowerReport, PromptReply, Question, RefreshMode,
    SystemExecutor, Target,
};
use ix_config::{ConfigSnapshot, ConfigStore, LOCAL, LocalIngress};
use ix_trace_rs::implements;
use ix_ui::{
    Alignment, Column, Completion, FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind, Table,
};

#[cfg(test)]
#[path = "cluster_tests.rs"]
pub(crate) mod tests;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::tunnel::AutoStart;

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Start,
    Stop,
    Status,
    Refresh,
    Down,
}

impl Route {
    const fn title(self) -> &'static str {
        match self {
            Self::Start => "ix local cluster start",
            Self::Stop => "ix local cluster stop",
            Self::Status => "ix local cluster status",
            Self::Refresh => "ix local cluster refresh-cert",
            Self::Down => "ix local cluster down",
        }
    }
}

/// Provider selection captured from the process environment.
pub(crate) struct Ambient {
    docker_context: Option<OsString>,
    docker_host: Option<OsString>,
    kubeconfig: Option<OsString>,
    lock_root: PathBuf,
}

impl Ambient {
    pub(crate) fn capture() -> Result<Self, Error> {
        let set = |name| env::var_os(name).filter(|value| !value.is_empty());
        Ok(Self {
            docker_context: set("DOCKER_CONTEXT"),
            docker_host: set("DOCKER_HOST"),
            kubeconfig: set("KUBECONFIG"),
            lock_root: home::home_dir()
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Unavailable,
                        "Could not resolve the cluster lock directory.",
                    )
                })?
                .join(".cache/ix/cluster-locks"),
        })
    }

    pub(crate) fn environment(&self) -> Environment<'_> {
        Environment {
            docker_context: self.docker_context.as_deref(),
            docker_host: self.docker_host.as_deref(),
            kubeconfig: self.kubeconfig.as_deref(),
            lock_root: &self.lock_root,
        }
    }
}

#[implements("FR-047-AC-14", "FR-071-AC-1", "FR-069-AC-1")]
pub(crate) fn run(
    route: Route,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    if matches!(route, Route::Down) && !args.get_flag("yes") && !has_prompt(args) {
        return Err(Error::new(
            ErrorCode::Unavailable,
            "Cluster teardown requires a terminal or explicit --yes.",
        )
        .into());
    }
    let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let ambient = Ambient::capture()?;
    let executor = SystemExecutor::process()?;
    let bound = Cluster::connect(&executor, target, ambient.environment())?;
    perform(route, args, output, &bound, &executor)
}

/// Write the report of what runs in the selected cluster.
#[implements("FR-190-AC-1", "FR-190-AC-3")]
pub(crate) fn inventory(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let name = target.name().to_owned();
    let ambient = Ambient::capture()?;
    let executor = SystemExecutor::process()?;
    let report = match Cluster::connect(&executor, target, ambient.environment()) {
        Ok(bound) => bound.inventory()?,
        Err(error) if error.code() == ErrorCode::Interrupted => return Err(error.into()),
        Err(_) => LocalReport::unobserved(name, ClusterState::Unreachable),
    };
    write_report(&report, output.stdout)
}

/// An incomplete report is still written, and exits as partial.
fn write_report(report: &LocalReport, stdout: &mut impl Write) -> Result<ExitCode, HostError> {
    let written = crate::lifecycle::write_json(report, stdout)?;
    Ok(if report.complete() {
        written
    } else {
        Outcome::Partial.into()
    })
}

/// Run one lifecycle route against an already bound cluster.
#[implements("FR-068-AC-5")]
fn perform<E: Executor>(
    route: Route,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    bound: &Cluster<'_, E>,
    executor: &E,
) -> Result<ExitCode, HostError> {
    match route {
        Route::Status => render_health(output, &bound.health()?),
        Route::Start => {
            let local = snapshot(args)?;
            let auto_start = local
                .get("tunnel.autoStart")
                .is_some_and(|value| value.as_bool() == Some(true));
            let credentials = |chart: &_| crate::tunnel::stored_credentials(args, chart);
            let roots = crate::config::invocation_roots(args)?;
            let mut tunnel = AutoStart::new(roots, executor, &credentials);
            let hook = auto_start.then_some(&mut tunnel as &mut dyn ix_cluster::TunnelHook);
            render_power(output, route, bound.power(Power::Start, hook))
        }
        Route::Stop => render_power(output, route, bound.power(Power::Stop, None)),
        Route::Down => {
            let result = bound.down(args.get_flag("yes"), |question| {
                prompt(output, question, executor)
            })?;
            let name = bound.target().name();
            let summary = match result {
                DownReport::Deleted => format!("Cluster {name} deleted."),
                DownReport::Absent => {
                    format!("Cluster '{name}' does not exist. Nothing to delete.")
                }
                DownReport::Cancelled => "Cancelled. Cluster not deleted.".into(),
            };
            let completion = if result == DownReport::Cancelled {
                Completion::Diagnostic(Record::warning("cluster_cancelled", &summary))
            } else {
                Completion::Success(&summary)
            };
            render_listing(output, route, &[], completion)
        }
        Route::Refresh => {
            let local = snapshot(args)?;
            let ingress = LocalIngress::resolve(&local, &process_env)?;
            let timeout = certificate_timeout()?;
            let mode = if args.get_flag("if-needed") {
                RefreshMode::IfNeeded
            } else {
                RefreshMode::Apply
            };
            let report = bound.refresh(mode, &ingress.hosts, timeout)?;
            let rows = report
                .ingress_sans
                .iter()
                .map(|name| ListingRow::Item(name, Some("DNS SAN")))
                .collect::<Vec<_>>();
            let hosts = ingress.hosts.join(", ");
            let summary = if report.applied {
                format!("Reconciled ix-tls and ix-dev-wildcard-cert for hosts: {hosts}.")
            } else {
                format!("Both certificates already cover the configured hosts ({hosts}).")
            };
            render_listing(output, route, &rows, Completion::Success(&summary))
        }
    }
}

fn process_env(name: &str) -> Option<OsString> {
    env::var_os(name)
}

pub(crate) fn snapshot(args: &ArgMatches) -> Result<ConfigSnapshot, HostError> {
    let namespaces = [LOCAL];
    let store = ConfigStore::new(crate::config::invocation_roots(args)?, &namespaces)?;
    Ok(store.snapshot("local", &process_env, &[])?)
}

pub(crate) fn certificate_timeout() -> Result<Duration, Error> {
    positive_seconds("IX_CERT_WAIT_TIMEOUT_SECONDS", 120)
}

/// Read a limit from the environment. An empty value selects the default.
pub(crate) fn positive_seconds(name: &str, default: u32) -> Result<Duration, Error> {
    let seconds = match env::var(name) {
        Ok(text) if text.is_empty() => Some(default),
        Ok(text) => text.parse().ok().filter(|value| *value > 0),
        Err(env::VarError::NotPresent) => Some(default),
        Err(env::VarError::NotUnicode(_)) => None,
    };
    seconds
        .map(|seconds| Duration::from_secs(u64::from(seconds)))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Invalid,
                format!("{name} must be a positive integer."),
            )
        })
}

pub(crate) fn has_prompt(args: &ArgMatches) -> bool {
    io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && env::var_os("TERM").is_none_or(|term| term != "dumb")
        && args.get_one::<DiagnosticsFormat>(crate::routes::DIAGNOSTICS_FORMAT)
            != Some(&DiagnosticsFormat::Json)
}

/// Present a teardown confirmation under the active provider cancellation scope.
#[implements("FR-069-AC-5")]
pub(crate) fn prompt(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    question: Question<'_>,
    executor: &impl Executor,
) -> Result<PromptReply, Error> {
    let (message, kind) = match question {
        Question::Delete(name) => (
            format!(
                "Delete kind cluster '{name}'? This will destroy all cluster state and cannot be undone."
            ),
            PromptKind::Confirm(false),
        ),
        Question::Name(name) => (
            format!("Type the cluster name '{name}' to confirm deletion:"),
            PromptKind::Text { masked: false },
        ),
    };
    let answer = output.terminal.prompt_cancellable(
        Prompt {
            message: &message,
            kind,
            hint: None,
        },
        || executor.check_cancelled().is_err(),
    );
    executor.check_cancelled()?;
    let answer = answer.map_err(|_| {
        Error::new(
            ErrorCode::Failed,
            "Could not read cluster teardown confirmation.",
        )
    })?;
    Ok(match answer {
        PromptAnswer::Confirmed => PromptReply::Confirmed,
        PromptAnswer::Text(text) => PromptReply::Text(text),
        _ => PromptReply::Cancelled,
    })
}

#[implements("FR-068-AC-3", "FR-068-AC-6")]
fn render_power(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    route: Route,
    outcome: Result<PowerReport, PowerFailure>,
) -> Result<ExitCode, HostError> {
    let (report, error) = match outcome {
        Ok(report) => (report, None),
        Err(failure) => {
            let (report, error) = failure.into_parts();
            (report, Some(error))
        }
    };
    let rows = report
        .nodes
        .iter()
        .map(|node| ListingRow::Item(&node.node, Some(node.outcome.state())))
        .collect::<Vec<_>>();
    if let Some(error) = error {
        return render_power_failure(output, route, &rows, error);
    }
    let incomplete = report
        .nodes
        .iter()
        .filter(|node| !node.outcome.verified())
        .count();
    let summary = match (report.api_ready, incomplete) {
        (Some(false), 0) => "Started all nodes. API not ready in 60s.".into(),
        (Some(true), 0) => "Started all nodes. API reachable.".into(),
        (None, 0) => "Stopped all nodes. Data preserved.".into(),
        (_, incomplete) => format!("{incomplete} node transition(s) could not be confirmed."),
    };
    let completion = if report.api_ready == Some(false) || incomplete > 0 {
        Completion::Diagnostic(Record::warning("cluster_degraded", &summary))
    } else {
        Completion::Success(&summary)
    };
    let result = render_listing(output, route, &rows, completion)?;
    if let Some(message) = &report.tunnel_warning {
        output
            .terminal
            .diagnostic(Record::warning("cluster_tunnel_start", message))
            .map_err(HostError::OutputWrite)?;
    }
    Ok(result)
}

fn render_power_failure(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    route: Route,
    rows: &[ListingRow<'_>],
    error: Error,
) -> Result<ExitCode, HostError> {
    if !rows.is_empty() {
        let text = output
            .renderer
            .listing(route.title(), FrameStatus::Failed, &[], rows, None);
        write_output(output.stdout, text.as_bytes())?;
    }
    Err(error.into())
}

fn render_health(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    health: &Health,
) -> Result<ExitCode, HostError> {
    let nodes: Vec<_> = health
        .nodes
        .iter()
        .map(|node| {
            [
                node.name.as_str(),
                if node.control_plane {
                    "control-plane"
                } else {
                    "worker"
                },
                if node.ready { "Ready" } else { "NotReady" },
                node.age.as_str(),
            ]
        })
        .collect();
    let restarts: Vec<_> = health
        .unhealthy_pods
        .iter()
        .map(|pod| pod.restarts.to_string())
        .collect();
    let pods: Vec<_> = health
        .unhealthy_pods
        .iter()
        .zip(&restarts)
        .map(|(pod, count)| {
            [
                pod.namespace.as_str(),
                pod.name.as_str(),
                pod.phase.as_str(),
                count.as_str(),
            ]
        })
        .collect();
    let node_rows: Vec<_> = nodes.iter().map(<[_; 4]>::as_slice).collect();
    let pod_rows: Vec<_> = pods.iter().map(<[_; 4]>::as_slice).collect();
    let node_columns = columns(["NAME", "ROLE", "STATUS", "AGE"]);
    let pod_columns = columns(["NAMESPACE", "NAME", "PHASE", "RESTARTS"]);
    let mut tables = vec![Table {
        columns: &node_columns,
        rows: &node_rows,
    }];
    let summary = format!("{} unhealthy pod(s).", pods.len());
    let tail = if pods.is_empty() {
        Completion::Success("All pods healthy.")
    } else {
        tables.push(Table {
            columns: &pod_columns,
            rows: &pod_rows,
        });
        Completion::Diagnostic(Record::warning("cluster_unhealthy_pods", &summary))
    };
    let text = output
        .renderer
        .table_report(Route::Status.title(), &tables, Some(tail));
    write_output(output.stdout, text.as_bytes())
}

fn columns(names: [&str; 4]) -> [Column<'_>; 4] {
    names.map(|name| Column {
        name,
        alignment: Alignment::Left,
    })
}

fn render_listing(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    route: Route,
    rows: &[ListingRow<'_>],
    completion: Completion<'_>,
) -> Result<ExitCode, HostError> {
    let text = output.renderer.listing(
        route.title(),
        FrameStatus::Passed,
        &[],
        rows,
        Some(completion),
    );
    write_output(output.stdout, text.as_bytes())
}
