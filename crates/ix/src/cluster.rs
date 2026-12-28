// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Transport and presentation for the first-party local cluster commands.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::{DiagnosticsFormat, Record};
use ix_cluster::{
    CertificateReport, Cluster, ClusterCompletion, ClusterReason, ClusterState, ClusterStatus,
    CreateOutcome, DownReport, Environment, Error, ErrorCode, Executor, Holder, LocalReport,
    NodeStatus, Observed, Power, PowerFailure, PowerReport, PromptReply, Question, RefreshMode,
    SystemExecutor, Target, UnhealthyPod,
};
use ix_config::{ConfigSnapshot, ConfigStore, LOCAL, LocalIngress};
use ix_trace_rs::implements;
use ix_ui::{
    Alignment, Column, Completion, FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind, Table,
};
use jiff::Timestamp;

#[cfg(test)]
#[path = "cluster_tests.rs"]
pub(crate) mod tests;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::events::AppEvents;
use crate::tunnel::AutoStart;

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Create,
    Start,
    Stop,
    Status,
    Refresh,
    Down,
}

impl Route {
    const fn title(self) -> &'static str {
        match self {
            Self::Create => "ix local cluster create",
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

    /// Directory of the locks of cluster changes.
    pub(crate) fn locks(&self) -> &Path {
        &self.lock_root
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

/// The cluster that this invocation selects.
pub(crate) fn selected_target() -> Result<Target, Error> {
    Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())
}

fn route_target(
    route: Route,
    args: &ArgMatches,
    configured_name: Option<&OsStr>,
) -> Result<Target, Error> {
    let name = if matches!(route, Route::Create) {
        args.get_one::<String>("name")
            .map(OsStr::new)
            .or(configured_name)
    } else {
        configured_name
    };
    Target::try_new(name)
}

/// The row by which a result names the cluster that it changed.
pub(crate) const fn cluster_row(name: &str) -> ListingRow<'_> {
    ListingRow::Info("Cluster", name)
}

#[implements("FR-047-AC-14", "FR-071-AC-1", "FR-069-AC-1", "FR-207-AC-3")]
pub(crate) fn run_observed(
    route: Route,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut AppEvents,
) -> Result<ExitCode, HostError> {
    if matches!(route, Route::Down) && !args.get_flag("yes") && !has_prompt(args) {
        return Err(Error::new(
            ErrorCode::Unavailable,
            "Cluster teardown requires a terminal or explicit --yes.",
        )
        .into());
    }
    let target = route_target(route, args, env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let ambient = Ambient::capture()?;
    let executor = SystemExecutor::process()?;
    run_on(
        route,
        args,
        output,
        target,
        ambient.environment(),
        &executor,
        events,
    )
}

#[implements("FR-204-AC-3")]
fn run_on<E: Executor>(
    route: Route,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    target: Target,
    environment: Environment<'_>,
    executor: &E,
    events: &mut AppEvents,
) -> Result<ExitCode, HostError> {
    let name = target.name().to_owned();
    match Cluster::connect(executor, target, environment) {
        Ok(bound) => perform(route, args, output, &bound, executor, events),
        Err(error) if matches!(route, Route::Status) && error.code() != ErrorCode::Interrupted => {
            write_status(args, output, &LocalReport::unverified(name, error.code()))
        }
        Err(error) => Err(error.into()),
    }
}

/// Write one report in the selected form.
#[implements("FR-190-AC-1", "FR-209-AC-5")]
fn write_status(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    report: &LocalReport,
) -> Result<ExitCode, HostError> {
    if !args.get_flag("json") {
        return render_status(output, &report.cluster);
    }
    let written = crate::lifecycle::write_json(report, output.stdout)?;
    Ok(status_exit(report.complete(), written))
}

/// Every status is written. Only a failed read makes the exit partial.
#[implements("FR-209-AC-2", "FR-209-AC-3")]
fn status_exit(complete: bool, written: ExitCode) -> ExitCode {
    if complete {
        written
    } else {
        Outcome::Partial.into()
    }
}

/// Run one lifecycle route against an already bound cluster.
#[implements("FR-068-AC-5", "FR-065-AC-5")]
fn perform<E: Executor>(
    route: Route,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    bound: &Cluster<'_, E>,
    executor: &E,
    events: &mut AppEvents,
) -> Result<ExitCode, HostError> {
    match route {
        Route::Create => {
            render_creation(output, args, bound.target().name(), bound.create_ready()?)
        }
        Route::Status if args.get_flag("json") => {
            write_status(args, output, &bound.inventory_with_events(events)?)
        }
        // The text shows no app, so it needs no read of them.
        Route::Status => render_status(output, &bound.status_with_events(events)?),
        Route::Start => {
            let local = snapshot(args)?;
            let auto_start = local
                .get("tunnel.autoStart")
                .is_some_and(|value| value.as_bool() == Some(true));
            let credentials = |chart: &_| crate::tunnel::stored_credentials(args, chart);
            let roots = crate::config::invocation_roots(args)?;
            let mut tunnel = AutoStart::new(roots, executor, &credentials);
            let hook = auto_start.then_some(&mut tunnel as &mut dyn ix_cluster::TunnelHook);
            let outcome = bound.power_with_events(Power::Start, hook, events);
            validate_power_completion(events, &outcome)?;
            render_power(output, route, bound.target().name(), outcome)
        }
        Route::Stop => {
            let outcome = bound.power_with_events(Power::Stop, None, events);
            validate_power_completion(events, &outcome)?;
            render_power(output, route, bound.target().name(), outcome)
        }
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
            render_refresh(
                output,
                route,
                bound.target().name(),
                &report,
                &ingress.hosts,
            )
        }
    }
}

/// Refuse to render a power result that disagrees with its terminal event.
#[implements("FR-207-AC-1")]
fn validate_power_completion(
    events: &AppEvents,
    outcome: &Result<PowerReport, PowerFailure>,
) -> Result<(), HostError> {
    let Some(ClusterCompletion::Power(completion)) = events.cluster_completion() else {
        return Err(HostError::InvalidInvocation(
            "Cluster power did not emit a terminal event.",
        ));
    };
    let matches = match outcome {
        Ok(report) => {
            let code = if report.api_ready == Some(false) {
                Some(ErrorCode::Timeout)
            } else if report.nodes.iter().any(|member| !member.outcome.verified()) {
                Some(ErrorCode::Failed)
            } else {
                None
            };
            completion.nodes == report.nodes
                && completion.api_ready == report.api_ready
                && completion.code == code
        }
        Err(failure) => completion.code == Some(failure.code()),
    };
    if matches {
        Ok(())
    } else {
        Err(HostError::InvalidInvocation(
            "Cluster power terminal event disagrees with its result.",
        ))
    }
}

#[implements("FR-162-AC-12")]
fn render_creation(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    args: &ArgMatches,
    name: &str,
    outcome: CreateOutcome,
) -> Result<ExitCode, HostError> {
    if args.get_flag("json") {
        let exit = crate::lifecycle::write_json(
            &serde_json::json!({"cluster": name, "status": outcome}),
            output.stdout,
        )?;
        if outcome != CreateOutcome::PresentUnready {
            return Ok(exit);
        }
    }
    let summary = match outcome {
        CreateOutcome::Created => format!("Cluster '{name}' created successfully."),
        CreateOutcome::AlreadyExists => format!("Cluster '{name}' already exists."),
        CreateOutcome::PresentUnready => {
            return Err(Error::new(
                ErrorCode::Unavailable,
                "The selected cluster is present, but its API readiness could not be confirmed.",
            )
            .into());
        }
    };
    render_listing(output, Route::Create, &[], Completion::Success(&summary))
}

fn render_refresh(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    route: Route,
    cluster: &str,
    report: &CertificateReport,
    hosts: &[String],
) -> Result<ExitCode, HostError> {
    let rows = std::iter::once(cluster_row(cluster))
        .chain(
            report
                .ingress_sans
                .iter()
                .map(|name| ListingRow::Item(name, Some("DNS SAN"))),
        )
        .collect::<Vec<_>>();
    let hosts = hosts.join(", ");
    let summary = if report.applied {
        format!("Reconciled ix-tls and ix-dev-wildcard-cert for hosts: {hosts}.")
    } else {
        format!("Both certificates already cover the configured hosts ({hosts}).")
    };
    render_listing(output, route, &rows, Completion::Success(&summary))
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
    name: &str,
    outcome: Result<PowerReport, PowerFailure>,
) -> Result<ExitCode, HostError> {
    let (report, error) = match outcome {
        Ok(report) => (report, None),
        Err(failure) => {
            let (report, error) = failure.into_parts();
            (report, Some(error))
        }
    };
    let rows = std::iter::once(cluster_row(name))
        .chain(
            report
                .nodes
                .iter()
                .map(|node| ListingRow::Item(&node.node, Some(node.outcome.state()))),
        )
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
    // The first row names the cluster, so a list of one row has no observation.
    if rows.len() > 1 {
        let text = output
            .renderer
            .listing(route.title(), FrameStatus::Failed, &[], rows, None);
        write_output(output.stdout, text.as_bytes())?;
    }
    Err(error.into())
}

/// Hours or days since `created_at`.
fn age(created_at: Timestamp, now: Timestamp) -> String {
    let elapsed = now.duration_since(created_at).as_secs().max(0);
    if elapsed >= 86_400 {
        format!("{}d", elapsed / 86_400)
    } else {
        format!("{}h", elapsed / 3_600)
    }
}

fn node_cells(node: &NodeStatus, now: Timestamp) -> [String; 4] {
    [
        node.name.clone(),
        if node.control_plane {
            "control-plane"
        } else {
            "worker"
        }
        .to_owned(),
        if node.ready { "Ready" } else { "NotReady" }.to_owned(),
        age(node.created_at, now),
    ]
}

fn pod_cells(pod: &UnhealthyPod) -> [String; 5] {
    [
        pod.namespace.clone(),
        pod.name.clone(),
        pod.phase.as_str().to_owned(),
        pod.reason.as_str().to_owned(),
        pod.restarts.to_string(),
    ]
}

/// The rows of one part that was read. A part without rows has no table.
fn cells<T, const N: usize>(
    part: &Observed<Vec<T>>,
    cells: impl Fn(&T) -> [String; N],
) -> Vec<[String; N]> {
    match part {
        Observed::Read { value } => value.iter().map(cells).collect(),
        _ => Vec::new(),
    }
}

/// What the operator learns from a complete status that is not ready.
fn degraded_summary(status: &ClusterStatus) -> String {
    let mut sentences = Vec::new();
    for reason in &status.reasons {
        sentences.push(match reason {
            ClusterReason::ApiNotReady {} => "The Kubernetes API is not ready.".to_owned(),
            ClusterReason::MemberStopped { node } => format!("Node {node} is stopped."),
            ClusterReason::NodeNotReady { node } => format!("Node {node} is not ready."),
            ClusterReason::PodsUnhealthy {} => {
                let count = cells(&status.unhealthy_pods, pod_cells).len();
                format!("{count} unhealthy pod(s).")
            }
            ClusterReason::MembershipUnreadable { .. } | ClusterReason::ApiUnreadable { .. } => {
                continue;
            }
        });
    }
    sentences.join(" ")
}

#[implements("FR-071-AC-1", "FR-071-AC-2", "FR-209-AC-1", "FR-209-AC-3")]
fn render_status(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    status: &ClusterStatus,
) -> Result<ExitCode, HostError> {
    let now = Timestamp::now();
    let nodes = cells(&status.nodes, |node| node_cells(node, now));
    let pods = cells(&status.unhealthy_pods, pod_cells);
    let node_rows: Vec<Vec<&str>> = nodes
        .iter()
        .map(|row| row.iter().map(String::as_str).collect())
        .collect();
    let pod_rows: Vec<Vec<&str>> = pods
        .iter()
        .map(|row| row.iter().map(String::as_str).collect())
        .collect();
    let node_rows: Vec<_> = node_rows.iter().map(Vec::as_slice).collect();
    let pod_rows: Vec<_> = pod_rows.iter().map(Vec::as_slice).collect();
    let node_columns = columns(["NAME", "ROLE", "STATUS", "AGE"]);
    let pod_columns = columns(["NAMESPACE", "NAME", "PHASE", "REASON", "RESTARTS"]);
    let mut tables = Vec::new();
    if matches!(status.nodes, Observed::Read { .. }) {
        tables.push(Table {
            columns: &node_columns,
            rows: &node_rows,
        });
    }
    if !pod_rows.is_empty() {
        tables.push(Table {
            columns: &pod_columns,
            rows: &pod_rows,
        });
    }
    let name = &status.name;
    let summary = match status.state {
        ClusterState::Ready => "All pods healthy.".to_owned(),
        ClusterState::Degraded => degraded_summary(status),
        ClusterState::Absent => {
            format!("Cluster '{name}' does not exist. Run `ix local init` to create it.")
        }
        ClusterState::Halted => {
            format!("Cluster '{name}' is stopped. Run `ix local cluster start` to start it.")
        }
        ClusterState::Unknown => format!("The state of cluster '{name}' is not known."),
    };
    let tail = match status.state {
        ClusterState::Ready => Completion::Success(&summary),
        ClusterState::Degraded => {
            Completion::Diagnostic(Record::warning("cluster_degraded", &summary))
        }
        ClusterState::Absent => Completion::Diagnostic(Record::warning("cluster_absent", &summary)),
        ClusterState::Halted => Completion::Diagnostic(Record::warning("cluster_halted", &summary)),
        ClusterState::Unknown => Completion::Diagnostic(Record::error("cluster_unknown", &summary)),
    };
    let text = output
        .renderer
        .table_report(Route::Status.title(), &tables, Some(tail));
    let written = write_output(output.stdout, text.as_bytes())?;
    render_status_diagnostics(output, status)?;
    Ok(status_exit(status.complete(), written))
}

/// Report each failed read with its code, and another process that changes the cluster.
#[implements("FR-209-AC-3", "FR-209-AC-4")]
fn render_status_diagnostics(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    status: &ClusterStatus,
) -> Result<(), HostError> {
    for reason in &status.reasons {
        let (code, subject) = match reason {
            ClusterReason::MembershipUnreadable { code } => (code, "members"),
            ClusterReason::ApiUnreadable { code } => (code, "Kubernetes API"),
            _ => continue,
        };
        let code = code.as_str();
        let message = format!("Could not read the {subject} of the cluster ({code}).");
        output
            .terminal
            .diagnostic(Record::error(code, &message))
            .map_err(HostError::OutputWrite)?;
    }
    let holder = match status.holder {
        Holder::Held => {
            Record::warning("cluster_held", "Another process is changing this cluster.")
        }
        Holder::Unknown if status.state != ClusterState::Unknown => Record::error(
            "cluster_holder_unknown",
            "Could not check whether another process is changing this cluster.",
        ),
        Holder::Idle | Holder::Unknown => return Ok(()),
    };
    output
        .terminal
        .diagnostic(holder)
        .map_err(HostError::OutputWrite)
}

fn columns<const N: usize>(names: [&str; N]) -> [Column<'_>; N] {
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
