// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Transport and presentation for the first-party local cluster commands.

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal as _, Write};
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::streams::{DiagnosticsFormat, Record};
use ix_cluster::{
    Cluster, DownReport, Environment, Error, ErrorCode, Executor, Health, Power, PowerFailure,
    PowerReport, PromptReply, Question, RefreshMode, SystemExecutor, Target,
};
use ix_config::{ConfigSnapshot, ConfigStore, LOCAL, LocalIngress};
use ix_trace_rs::implements;
use ix_ui::{
    Alignment, Column, Completion, FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind, Table,
};

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};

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

#[implements("FR-066-AC-7")]
pub(crate) fn init(args: &ArgMatches) -> Result<ExitCode, HostError> {
    crate::secrets::preflight_cluster_init(args)?;
    Err(Error::new(
        ErrorCode::Unavailable,
        "Local init requires native deployment and identity providers.",
    )
    .into())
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
    let lock_root = home::home_dir()
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Unavailable,
                "Could not resolve the cluster lock directory.",
            )
        })?
        .join(".cache/ix/cluster-locks");
    let docker_context = env::var_os("DOCKER_CONTEXT").filter(|value| !value.is_empty());
    let docker_host = env::var_os("DOCKER_HOST").filter(|value| !value.is_empty());
    let kubeconfig = env::var_os("KUBECONFIG").filter(|value| !value.is_empty());
    let executor = SystemExecutor::process()?;
    let bound = Cluster::connect(
        &executor,
        target,
        Environment {
            docker_context: docker_context.as_deref(),
            docker_host: docker_host.as_deref(),
            kubeconfig: kubeconfig.as_deref(),
            lock_root: &lock_root,
        },
    )?;
    match route {
        Route::Status => render_health(output, &bound.health()?),
        Route::Start => {
            let local = snapshot(args)?;
            let auto_start = local
                .get("tunnel.autoStart")
                .is_some_and(|value| value.as_bool() == Some(true));
            let mut tunnel = MissingTunnel;
            let hook = auto_start.then_some(&mut tunnel as &mut dyn ix_cluster::TunnelHook);
            render_power(output, route, bound.power(Power::Start, hook))
        }
        Route::Stop => render_power(output, route, bound.power(Power::Stop, None)),
        Route::Down => {
            let result = bound.down(args.get_flag("yes"), |question| {
                prompt(output, question, &executor)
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

struct MissingTunnel;

impl ix_cluster::TunnelHook for MissingTunnel {
    fn reconcile(&mut self, _target: &Target, _context: &ix_cluster::Context) -> Result<(), Error> {
        Err(Error::new(
            ErrorCode::Unavailable,
            "Tunnel auto-start is unavailable in this installation.",
        ))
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

fn certificate_timeout() -> Result<Duration, Error> {
    match env::var("IX_CERT_WAIT_TIMEOUT_SECONDS") {
        Ok(text) if !text.is_empty() => {
            let secs: u32 = text
                .parse()
                .ok()
                .filter(|value| *value > 0)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Invalid,
                        "IX_CERT_WAIT_TIMEOUT_SECONDS must be a positive integer.",
                    )
                })?;
            Ok(Duration::from_secs(u64::from(secs)))
        }
        Ok(_) | Err(env::VarError::NotPresent) => Ok(Duration::from_secs(120)),
        Err(env::VarError::NotUnicode(_)) => Err(Error::new(
            ErrorCode::Invalid,
            "IX_CERT_WAIT_TIMEOUT_SECONDS must be a positive integer.",
        )),
    }
}

fn has_prompt(args: &ArgMatches) -> bool {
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

#[cfg(test)]
mod tests {
    use ix_cli_kit::streams::DiagnosticsFormat;
    use ix_trace_rs::trace;

    use super::{Error, ErrorCode, InvocationOutput, ListingRow, Route, render_power_failure};
    use crate::terminal::Terminal;

    #[test]
    #[trace("FR-068-AC-6")]
    fn interrupted_power_renders_all_rows_and_keeps_interrupt_exit()
    -> Result<(), Box<dyn std::error::Error>> {
        let terminal = Terminal::piped();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut session = terminal.diagnostic_session(&mut stderr, DiagnosticsFormat::default());
        let mut output = InvocationOutput {
            stdout: &mut stdout,
            renderer: terminal.stdout,
            terminal: &mut session,
        };
        let rows = [
            ListingRow::Item("control-plane", Some("running")),
            ListingRow::Item("worker", Some("transition outcome unknown")),
            ListingRow::Item("worker2", Some("skipped")),
        ];
        let failure = render_power_failure(
            &mut output,
            Route::Start,
            &rows,
            Error::new(ErrorCode::Interrupted, "fixture interrupted"),
        )
        .err()
        .ok_or("expected interrupt exit")?;
        assert_eq!(failure.exit_code(), std::process::ExitCode::from(130));
        let text = String::from_utf8(stdout)?;
        for field in [
            "control-plane",
            "running",
            "transition outcome unknown",
            "worker2",
            "skipped",
        ] {
            assert!(text.contains(field), "{field} missing from {text:?}");
        }
        Ok(())
    }
}
