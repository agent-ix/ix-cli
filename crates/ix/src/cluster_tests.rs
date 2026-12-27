// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Lifecycle routes over a disposable synthetic kind provider.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::ArgMatches;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_cluster::{
    ApiConnection, ApiReadiness, CertificateReport, ClusterCompletion, ClusterEvent, ClusterState,
    CommandRequest, CommandResult, Context, Environment, Error, ErrorCode, Executor, LocalReport,
    PowerCompletion, PowerReport, Program,
};
use ix_lifecycle::EventSink as _;
use ix_trace_rs::trace;
use serde_json::json;

use super::{InvocationOutput, ListingRow, Route, render_power_failure, render_refresh, run_on};
use crate::diagnostics::HostError;
use crate::dispatch::{BaseDistribution, BuiltinRoute, Providers};
use crate::events::AppEvents;
use crate::terminal::Terminal;

const NAME: &str = "fixture";
const CONTROL: &str = "fixture-control-plane";
const WORKER: &str = "fixture-worker";

/// One synthetic kind cluster with a running control plane and a stopped worker.
pub(crate) struct SyntheticKind {
    name: &'static str,
    host_target: Option<&'static str>,
    present: Cell<bool>,
    control_running: Cell<bool>,
    has_worker: bool,
    worker_running: Cell<bool>,
    refuse_worker: bool,
    kubeconfig: Kubeconfig,
    readiness: ApiReadiness,
    nodes: Observation,
    pods: Observation,
    started: Instant,
    paused: Cell<Duration>,
    creations: Cell<usize>,
    exports: Cell<usize>,
    deletions: Cell<usize>,
    changes: RefCell<Vec<String>>,
    unexpected: RefCell<Vec<String>>,
}

#[derive(Clone, Copy)]
enum Kubeconfig {
    Available,
    Failed,
    TimedOut,
}

/// Provider answer to one status read.
#[derive(Clone, Debug)]
enum Observation {
    Reply(String),
    Refused,
    TimedOut,
}

impl Observation {
    fn read(&self) -> Result<CommandResult, Error> {
        match self {
            Self::Reply(text) => Ok(reply(0, text.as_str())),
            Self::Refused => Ok(reply(1, "")),
            Self::TimedOut => Err(Error::new(
                ErrorCode::Timeout,
                "Synthetic Kubernetes timeout.",
            )),
        }
    }
}

impl Default for SyntheticKind {
    fn default() -> Self {
        Self {
            name: NAME,
            host_target: Some(NAME),
            present: Cell::new(true),
            control_running: Cell::new(true),
            has_worker: true,
            worker_running: Cell::new(false),
            refuse_worker: false,
            kubeconfig: Kubeconfig::Available,
            readiness: ApiReadiness::Ready,
            nodes: Observation::Reply(json!({"items": []}).to_string()),
            pods: Observation::Reply(json!({"items": []}).to_string()),
            started: Instant::now(),
            paused: Cell::new(Duration::ZERO),
            creations: Cell::new(0),
            exports: Cell::new(0),
            deletions: Cell::new(0),
            changes: RefCell::default(),
            unexpected: RefCell::default(),
        }
    }
}

impl SyntheticKind {
    /// Run a route against this provider under an isolated lock directory.
    pub(crate) fn run(
        &self,
        route: Route,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
        lock_root: &Path,
    ) -> Result<ExitCode, HostError> {
        let target = super::route_target(route, args, self.host_target.map(OsStr::new))?;
        run_on(
            route,
            args,
            output,
            target,
            Environment {
                docker_context: None,
                docker_host: Some(OsStr::new("unix:///unreachable-fixture.sock")),
                kubeconfig: None,
                lock_root,
            },
            self,
            &mut AppEvents::default(),
        )
    }

    /// Named kind deletions observed by the provider.
    pub(crate) fn deletions(&self) -> usize {
        self.deletions.get()
    }

    fn container(&self, name: &str, id: &str, running: bool) -> serde_json::Value {
        json!({
            "Id": id.repeat(64),
            "Name": format!("/{name}"),
            "Config": {"Labels": {"io.x-k8s.kind.cluster": self.name}},
            "State": {"Running": running},
        })
    }

    fn client_config(&self) -> serde_json::Value {
        json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{"name": self.name, "cluster": {
                "server": "https://127.0.0.1:54321", "certificate-authority-data": "VEFSR0VU",
            }}],
            "contexts": [{"name": format!("kind-{}", self.name), "context": {"cluster": self.name, "user": "admin"}}],
            "users": [{"name": "admin", "user": {"token": "synthetic-token"}}],
            "current-context": "unrelated",
        })
    }
}

fn reply(code: i32, stdout: impl Into<Vec<u8>>) -> CommandResult {
    CommandResult {
        code: Some(code),
        stdout: stdout.into(),
        stderr: Vec::new(),
    }
}

impl Executor for SyntheticKind {
    #[expect(
        clippy::too_many_lines,
        reason = "the fixture enumerates the exact provider argv surface"
    )]
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        let args: Vec<_> = request
            .args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect();
        let args: Vec<_> = args.iter().map(AsRef::as_ref).collect();
        let control = format!("{}-control-plane", self.name);
        let worker = format!("{}-worker", self.name);
        let control_id = "a".repeat(64);
        let worker_id = "b".repeat(64);
        let cluster = self.name;
        let context = format!("kind-{cluster}");
        Ok(match (request.program, args.as_slice()) {
            (Program::Docker, ["info", ..]) => reply(0, "fixture-daemon"),
            (Program::Docker, ["inspect", "--type=container", "--", node, rest @ ..])
                if *node == control
                    && ((!self.has_worker && rest.is_empty())
                        || (self.has_worker && *rest == [worker.as_str()])) =>
            {
                let mut containers =
                    vec![self.container(&control, "a", self.control_running.get())];
                if self.has_worker {
                    containers.push(self.container(&worker, "b", self.worker_running.get()));
                }
                reply(0, json!(containers).to_string())
            }
            (Program::Docker, [operation @ ("start" | "stop"), "--", id]) if *id == control_id => {
                self.control_running.set(*operation == "start");
                self.changes
                    .borrow_mut()
                    .push(format!("{operation} {control}"));
                reply(0, "")
            }
            (Program::Docker, ["start", "--", id]) if self.has_worker && *id == worker_id => {
                self.worker_running.set(!self.refuse_worker);
                reply(i32::from(self.refuse_worker), "")
            }
            (Program::Docker, ["stop", "--", id]) if self.has_worker && *id == worker_id => {
                self.worker_running.set(false);
                reply(0, "")
            }
            (Program::Kind, ["get", "clusters"]) => reply(
                0,
                if self.present.get() {
                    format!("{cluster}\nneighbor\n")
                } else {
                    "neighbor\n".into()
                },
            ),
            (Program::Kind, ["get", "nodes", "--name", name]) if *name == cluster => {
                let nodes = if self.has_worker {
                    format!("{control}\n{worker}\n")
                } else {
                    format!("{control}\n")
                };
                reply(0, nodes)
            }
            (Program::Kind, ["create", "cluster", "--config", "-", "--name", name])
                if *name == cluster =>
            {
                let config: serde_json::Value =
                    serde_json::from_slice(request.input).map_err(|_| {
                        Error::new(ErrorCode::Invalid, "Invalid synthetic kind config.")
                    })?;
                assert_eq!(
                    config,
                    json!({
                        "kind": "Cluster",
                        "apiVersion": "kind.x-k8s.io/v1alpha4",
                        "networking": {"apiServerAddress": "127.0.0.1"}
                    }),
                );
                assert!(!self.present.replace(true));
                self.creations.set(self.creations.get() + 1);
                reply(0, "")
            }
            (Program::Kind, ["export", "kubeconfig", "--name", name]) if *name == cluster => {
                self.exports.set(self.exports.get() + 1);
                reply(0, "")
            }
            (Program::Kind, ["get", "kubeconfig", "--name", name]) if *name == cluster => {
                match self.kubeconfig {
                    Kubeconfig::Available => reply(0, self.client_config().to_string()),
                    Kubeconfig::Failed => reply(1, ""),
                    Kubeconfig::TimedOut => {
                        return Err(Error::new(ErrorCode::Timeout, "Synthetic kind timeout."));
                    }
                }
            }
            (Program::Kubectl, ["config", "view", ..]) => {
                reply(0, self.client_config().to_string())
            }
            (Program::Kubectl, ["--context", name, "get", "nodes", "-o", "json"])
                if *name == context =>
            {
                self.nodes.read()?
            }
            (Program::Kubectl, ["--context", name, "get", "pods", "-A", "-o", "json"])
                if *name == context =>
            {
                self.pods.read()?
            }
            (Program::Kubectl, ["--context", name, "get", _, "-A", "-o", "json"])
                if *name == context =>
            {
                reply(0, json!({"items": []}).to_string())
            }
            (Program::Kind, ["delete", "cluster", "--name", name]) if *name == cluster => {
                self.changes.borrow_mut().push(format!("delete {cluster}"));
                self.deletions.set(self.deletions.get() + 1);
                self.present.set(false);
                reply(0, "")
            }
            _ => {
                self.unexpected.borrow_mut().push(args.join(" "));
                return Err(Error::new(
                    ErrorCode::Unavailable,
                    "Unexpected synthetic provider call.",
                ));
            }
        })
    }

    fn connect_api(
        &self,
        _endpoint: SocketAddr,
        _timeout: Duration,
    ) -> Result<ApiConnection, Error> {
        Ok(ApiConnection::Connected)
    }

    fn api_readiness(&self, context: &Context, _timeout: Duration) -> Result<ApiReadiness, Error> {
        assert_eq!(context.name(), format!("kind-{}", self.name));
        Ok(self.readiness)
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        Ok(())
    }

    fn now(&self) -> Instant {
        self.started + self.paused.get()
    }

    fn pause(&self, duration: Duration) {
        self.paused.set(self.paused.get() + duration);
    }
}

struct SyntheticRoute<'a> {
    kind: &'a SyntheticKind,
    lock_root: &'a Path,
}

impl Providers for SyntheticRoute<'_> {
    fn builtin(
        &self,
        route: BuiltinRoute<'_>,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        let route = match route.0.as_slice() {
            ["local", "status" | "list"] | ["local", "cluster", "status"] => Route::Status,
            ["local", "cluster", "create"] => Route::Create,
            ["local", "cluster", "start"] => Route::Start,
            ["local", "cluster", "stop"] => Route::Stop,
            ["local", "cluster", "down"] => Route::Down,
            path => return Err(HostError::BuiltinUnavailable(path.join(" "))),
        };
        self.kind.run(route, args, output, self.lock_root)
    }
}

#[trace("FR-162-AC-12")]
#[test]
fn mcp_lifecycle_creates_one_kind_and_checks_readiness_without_bootstrapping()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let kind = SyntheticKind {
        present: Cell::new(false),
        ..SyntheticKind::default()
    };
    let args = [
        "--diagnostics-format=json",
        "local",
        "cluster",
        "create",
        "--name",
        NAME,
        "--json",
    ];
    for status in ["created", "already_exists"] {
        let result = run_route(&kind, root.path(), &args)?;
        assert_eq!(result.exit, ExitCode::SUCCESS, "{}", result.stderr);
        assert!(result.stderr.is_empty());
        let value: serde_json::Value = serde_json::from_str(&result.stdout)?;
        assert_eq!(value, json!({"cluster": NAME, "status": status}));
    }
    assert_eq!(kind.creations.get(), 1);
    assert_eq!(kind.exports.get(), 1);

    let unready = SyntheticKind {
        readiness: ApiReadiness::Pending,
        ..SyntheticKind::default()
    };
    let result = run_route(&unready, root.path(), &args)?;
    assert_ne!(result.exit, ExitCode::SUCCESS);
    let value: serde_json::Value = serde_json::from_str(&result.stdout)?;
    assert_eq!(value, json!({"cluster": NAME, "status": "present_unready"}));
    assert!(
        result
            .stderr
            .contains("its API readiness could not be confirmed")
    );
    assert_eq!(unready.creations.get(), 0);
    assert_eq!(unready.exports.get(), 0);

    let failed_creation = SyntheticKind {
        present: Cell::new(false),
        readiness: ApiReadiness::Pending,
        ..SyntheticKind::default()
    };
    let result = run_route(&failed_creation, root.path(), &args)?;
    assert_ne!(result.exit, ExitCode::SUCCESS);
    assert!(result.stdout.is_empty());
    assert!(result.stderr.contains("did not become ready"));
    assert_eq!(failed_creation.creations.get(), 1);

    let unverified_context = SyntheticKind {
        kubeconfig: Kubeconfig::Failed,
        ..SyntheticKind::default()
    };
    let result = run_route(&unverified_context, root.path(), &args)?;
    assert_ne!(result.exit, ExitCode::SUCCESS);
    assert!(result.stdout.is_empty());
    assert!(result.stderr.contains("cluster_target_unverified"));
    assert_eq!(unverified_context.creations.get(), 0);
    Ok(())
}

struct Outcome {
    exit: ExitCode,
    stdout: String,
    stderr: String,
}

fn invocation(root: &Path, route: &[&str]) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("ix"),
        "--no-project-config".into(),
        "--config-root".into(),
        root.into(),
    ];
    args.extend(route.iter().map(OsString::from));
    args
}

/// Run a native lifecycle route against the synthetic cluster.
fn run_route(
    kind: &SyntheticKind,
    root: &Path,
    route: &[&str],
) -> Result<Outcome, Box<dyn std::error::Error>> {
    let lock_root = root.join("locks");
    let providers = SyntheticRoute {
        kind,
        lock_root: &lock_root,
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let exit = crate::execute(
        &invocation(root, route),
        &providers,
        &mut stdout,
        &mut stderr,
        &Terminal::piped(),
    );
    assert_eq!(*kind.unexpected.borrow(), [] as [String; 0]);
    Ok(Outcome {
        exit,
        stdout: String::from_utf8(stdout)?,
        stderr: String::from_utf8(stderr)?,
    })
}

/// Start the synthetic cluster with `tunnel.autoStart` stored in an isolated config root.
fn start(kind: &SyntheticKind, auto_start: bool) -> Result<Outcome, Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let value = if auto_start { "true" } else { "false" };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let exit = crate::execute(
        &invocation(
            root.path(),
            &["config", "set", "local", "tunnel.autoStart", value],
        ),
        &BaseDistribution::new(&[]),
        &mut stdout,
        &mut stderr,
        &Terminal::piped(),
    );
    assert_eq!(
        exit,
        ExitCode::SUCCESS,
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    run_route(kind, root.path(), &["local", "cluster", "start"])
}

const STATUS_ROUTES: [&[&str]; 2] = [&["local", "status"], &["local", "cluster", "status"]];

#[test]
#[trace("FR-204-AC-3")]
fn native_routes_discover_and_operate_on_the_default_npm_cluster()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    // npm leaves a single control plane, with no ix-owned inventory to import.
    let kind = SyntheticKind {
        name: "platform",
        host_target: None,
        has_worker: false,
        nodes: Observation::Reply(json!({"items": [{
            "metadata": {"name": "platform-control-plane", "creationTimestamp": "2026-01-01T00:00:00Z"},
            "status": {"conditions": [{"type": "Ready", "status": "True"}]},
        }]}).to_string()),
        ..SyntheticKind::default()
    };
    let run = |args| -> Result<String, Box<dyn std::error::Error>> {
        let result = run_route(&kind, root.path(), args)?;
        assert_eq!(result.exit, ExitCode::SUCCESS, "{}", result.stderr);
        Ok(result.stdout)
    };
    let state = || -> Result<ClusterState, Box<dyn std::error::Error>> {
        let output = run(&["local", "cluster", "status", "--json"])?;
        let report: LocalReport = serde_json::from_str(&output)?;
        assert_eq!(report.cluster.name, "platform");
        Ok(report.cluster.state)
    };
    assert_eq!(state()?, ClusterState::Ready);
    run(&["local", "cluster", "stop"])?;
    assert_eq!(state()?, ClusterState::Halted);
    run(&["local", "cluster", "start"])?;
    assert_eq!(state()?, ClusterState::Ready);
    let deleted = run(&["local", "cluster", "down", "--yes"])?;
    assert!(deleted.contains("Cluster platform deleted."), "{deleted}");
    assert_eq!(state()?, ClusterState::Absent);
    assert_eq!(
        *kind.changes.borrow(),
        [
            "stop platform-control-plane",
            "start platform-control-plane",
            "delete platform"
        ]
    );
    Ok(())
}

/// A ready control plane and a worker. The creation time lies in the future, which keeps the
/// rendered age fixed.
fn node_list(worker_ready: bool) -> String {
    let node = |name: &str, taints: serde_json::Value, ready: bool| {
        json!({
            "metadata": {"name": name, "creationTimestamp": "2100-01-01T00:00:00Z"},
            "spec": {"taints": taints},
            "status": {"conditions": [
                {"type": "Ready", "status": if ready { "True" } else { "False" }},
            ]},
        })
    };
    json!({"items": [
        node(CONTROL, json!([{"effect": "NoSchedule"}]), true),
        node(WORKER, json!([]), worker_ready),
    ]})
    .to_string()
}

fn pod_list(waiting: bool) -> String {
    let mut pods = vec![
        json!({"metadata": {"name": "serving", "namespace": "apps"}, "status": {
            "phase": "Running", "conditions": [{"type": "Ready", "status": "True"}],
        }}),
        json!({"metadata": {"name": "migrated", "namespace": "apps"}, "status": {"phase": "Succeeded"}}),
    ];
    if waiting {
        pods.push(json!({
            "metadata": {"name": "waiting", "namespace": "queue"},
            "status": {"phase": "Pending", "containerStatuses": [
                {"restartCount": 2}, {"restartCount": 3},
            ]},
        }));
    }
    json!({ "items": pods }).to_string()
}

/// Cells of the rendered line that starts with `name`.
fn row<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    text.lines()
        .map(|line| {
            line.split(|ch: char| ch.is_whitespace() || "│|".contains(ch))
                .filter(|cell| !cell.is_empty())
                .collect::<Vec<_>>()
        })
        .find(|cells| cells.contains(&name))
        .unwrap_or_default()
}

/// The text without the line breaks of the renderer.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
#[trace("FR-071-AC-1", "FR-071-AC-2", "FR-209-AC-1", "FR-209-AC-2")]
fn both_status_routes_render_the_same_nodes_and_unhealthy_pods()
-> Result<(), Box<dyn std::error::Error>> {
    for waiting in [false, true] {
        let mut rendered = Vec::new();
        for route in STATUS_ROUTES {
            let root = tempfile::tempdir()?;
            let kind = SyntheticKind {
                worker_running: Cell::new(!waiting),
                nodes: Observation::Reply(node_list(!waiting)),
                pods: Observation::Reply(pod_list(waiting)),
                ..SyntheticKind::default()
            };
            let outcome = run_route(&kind, root.path(), route)?;
            assert_eq!(outcome.exit, ExitCode::SUCCESS, "{}", outcome.stderr);
            assert_eq!(outcome.stderr, "");
            assert_eq!(kind.worker_running.get(), !waiting);
            rendered.push(outcome.stdout);
        }
        let [first, second] = rendered.as_slice() else {
            return Err("expected one report per status route".into());
        };
        assert_eq!(first, second);
        assert_eq!(
            row(first, CONTROL),
            [CONTROL, "control-plane", "Ready", "0h"]
        );
        let worker = if waiting { "NotReady" } else { "Ready" };
        assert_eq!(row(first, WORKER), [WORKER, "worker", worker, "0h"]);
        assert!(!first.contains("serving") && !first.contains("migrated"));
        let text = flat(first);
        assert_eq!(text.contains("All pods healthy."), !waiting, "{first}");
        for reason in [
            "Node fixture-worker is stopped.",
            "Node fixture-worker is not ready.",
            "1 unhealthy pod(s).",
        ] {
            assert_eq!(text.contains(reason), waiting, "{first}");
        }
        let expected: &[&str] = if waiting {
            &["queue", "waiting", "Pending", "not_running", "5"]
        } else {
            &[]
        };
        assert_eq!(row(first, "waiting"), expected);
    }
    Ok(())
}

#[test]
#[trace("FR-209-AC-2")]
fn an_absent_cluster_is_reported_with_its_remedy_and_exit_zero()
-> Result<(), Box<dyn std::error::Error>> {
    for route in STATUS_ROUTES {
        let root = tempfile::tempdir()?;
        let kind = SyntheticKind {
            present: Cell::new(false),
            // An absent cluster needs no Kubernetes read.
            nodes: Observation::Refused,
            pods: Observation::Refused,
            ..SyntheticKind::default()
        };
        let outcome = run_route(&kind, root.path(), route)?;
        assert_eq!(outcome.exit, ExitCode::SUCCESS, "{}", outcome.stderr);
        let text = flat(&outcome.stdout);
        assert!(
            text.contains("does not exist. Run `ix local init` to create it."),
            "{text}"
        );
        assert!(!text.contains("All pods healthy."), "{text}");
    }
    Ok(())
}

#[test]
#[trace("FR-071-AC-2", "FR-209-AC-3")]
fn a_failed_status_read_keeps_the_proved_part_and_exits_nonzero()
-> Result<(), Box<dyn std::error::Error>> {
    let faults = [
        (Observation::Refused, "cluster_provider_failed"),
        (Observation::TimedOut, "cluster_timeout"),
        (
            Observation::Reply(r#"{"items":[{}]}"#.into()),
            "cluster_provider_failed",
        ),
    ];
    for route in STATUS_ROUTES {
        for (fault, code) in &faults {
            for (nodes, pods) in [
                (fault.clone(), Observation::Reply(pod_list(true))),
                (Observation::Reply(node_list(true)), fault.clone()),
            ] {
                let proves_nodes =
                    matches!(&nodes, Observation::Reply(text) if text.contains(CONTROL));
                let root = tempfile::tempdir()?;
                let kind = SyntheticKind {
                    nodes,
                    pods,
                    ..SyntheticKind::default()
                };
                let outcome = run_route(&kind, root.path(), route)?;
                assert_eq!(outcome.exit, ExitCode::from(1), "{fault:?}");
                assert!(outcome.stderr.contains(code), "{}", outcome.stderr);
                let text = &outcome.stdout;
                assert_eq!(!row(text, CONTROL).is_empty(), proves_nodes, "{text}");
                assert_eq!(row(text, "waiting").is_empty(), proves_nodes, "{text}");
                assert!(!text.contains("All pods healthy."), "{text}");
                assert!(flat(text).contains("is not known."), "{text}");
                assert!(!kind.worker_running.get());
            }
        }
    }
    Ok(())
}

#[test]
#[trace("FR-209-AC-5", "FR-209-AC-1", "FR-209-AC-3", "FR-065-AC-5")]
fn the_three_machine_routes_write_one_local_report() -> Result<(), Box<dyn std::error::Error>> {
    for (pods, exit) in [
        (Observation::Reply(pod_list(true)), ExitCode::SUCCESS),
        (Observation::Refused, ExitCode::from(1)),
    ] {
        let mut reports = Vec::new();
        for route in [
            ["local", "status", "--json"].as_slice(),
            &["local", "cluster", "status", "--json"],
            &["local", "list", "--json"],
        ] {
            let root = tempfile::tempdir()?;
            let kind = SyntheticKind {
                nodes: Observation::Reply(node_list(true)),
                pods: pods.clone(),
                ..SyntheticKind::default()
            };
            let outcome = run_route(&kind, root.path(), route)?;
            assert_eq!(outcome.exit, exit, "{}", outcome.stderr);
            assert_eq!(outcome.stderr, "");
            reports.push(serde_json::from_str::<LocalReport>(&outcome.stdout)?);
        }
        let [status, cluster, list] = reports.as_slice() else {
            return Err("expected one report per route".into());
        };
        assert!(status == cluster && cluster == list);
        assert_eq!(status.cluster.name, NAME);
        assert_eq!(status.complete(), exit == ExitCode::SUCCESS);
    }
    Ok(())
}

#[test]
#[trace("FR-053-AC-3", "FR-068-AC-5", "FR-065-AC-5")]
fn enabled_auto_start_without_a_tunnel_provider_warns_and_keeps_the_start_result()
-> Result<(), Box<dyn std::error::Error>> {
    for auto_start in [true, false] {
        let kind = SyntheticKind::default();
        let outcome = start(&kind, auto_start)?;
        assert_eq!(outcome.exit, ExitCode::SUCCESS, "{}", outcome.stderr);
        assert!(kind.worker_running.get());
        assert!(
            outcome.stdout.contains("Started all nodes. API reachable."),
            "{}",
            outcome.stdout
        );
        let row = outcome.stdout.lines().find(|line| line.contains("Cluster"));
        assert!(
            row.is_some_and(|row| row.contains(NAME)),
            "{}",
            outcome.stdout
        );
        // The warning wraps, and a long temporary path moves the line breaks.
        let unwrapped: String = outcome.stderr.split_whitespace().collect();
        assert_eq!(
            unwrapped
                .matches("tunnel/routing-profile.yamldoesnotexist")
                .count(),
            usize::from(auto_start),
            "{}",
            outcome.stderr
        );
    }
    Ok(())
}

#[test]
#[trace("FR-065-AC-5")]
fn stop_names_the_bound_cluster() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let kind = SyntheticKind::default();
    let outcome = run_route(&kind, root.path(), &["local", "cluster", "stop"])?;
    assert_eq!(outcome.exit, ExitCode::SUCCESS, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("Cluster  fixture"),
        "{}",
        outcome.stdout
    );
    assert!(!kind.control_running.get());
    Ok(())
}

#[test]
#[trace("FR-065-AC-5")]
fn certificate_refresh_names_the_bound_cluster() -> Result<(), Box<dyn std::error::Error>> {
    let terminal = Terminal::piped();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut session = terminal.diagnostic_session(&mut stderr, DiagnosticsFormat::default());
    let mut output = InvocationOutput {
        stdout: &mut stdout,
        renderer: terminal.stdout,
        terminal: &mut session,
        command_failed: false,
    };
    let report = CertificateReport {
        applied: true,
        ingress_sans: BTreeSet::from(["*.dev.ix".to_owned()]),
    };
    let exit = render_refresh(
        &mut output,
        Route::Refresh,
        NAME,
        &report,
        &["dev.ix".to_owned()],
    )?;
    assert_eq!(exit, ExitCode::SUCCESS);
    let stdout = String::from_utf8(stdout)?;
    assert!(stdout.contains("Cluster  fixture"), "{stdout}");
    assert!(stdout.contains("Reconciled ix-tls"), "{stdout}");
    assert!(stdout.contains("*.dev.ix"), "{stdout}");
    Ok(())
}

#[test]
#[trace("FR-068-AC-4")]
fn readiness_deadline_warns_with_exit_zero_and_skips_the_tunnel()
-> Result<(), Box<dyn std::error::Error>> {
    let kind = SyntheticKind {
        readiness: ApiReadiness::Pending,
        ..SyntheticKind::default()
    };
    let outcome = start(&kind, true)?;
    assert_eq!(outcome.exit, ExitCode::SUCCESS, "{}", outcome.stderr);
    assert_eq!(kind.paused.get(), Duration::from_secs(60));
    assert!(
        outcome.stdout.contains("API not ready in 60s."),
        "{}",
        outcome.stdout
    );
    assert_eq!(outcome.stderr, "");
    Ok(())
}

#[test]
#[trace("FR-068-AC-4")]
fn unavailable_kubeconfig_after_an_unverified_worker_transition_exits_nonzero()
-> Result<(), Box<dyn std::error::Error>> {
    for kubeconfig in [Kubeconfig::Failed, Kubeconfig::TimedOut] {
        let kind = SyntheticKind {
            refuse_worker: true,
            kubeconfig,
            ..SyntheticKind::default()
        };
        let outcome = start(&kind, true)?;
        assert_eq!(outcome.exit, ExitCode::from(1));
        for field in [CONTROL, "running", WORKER, "transition failed"] {
            assert!(
                outcome.stdout.contains(field),
                "{field}: {}",
                outcome.stdout
            );
        }
        assert!(!outcome.stdout.contains("Started all nodes"));
        assert!(
            outcome.stderr.contains(
                "The selected kubeconfig does not verify against the named kind cluster."
            ),
            "{}",
            outcome.stderr
        );
        assert!(!outcome.stderr.contains("cloudflared"));
    }
    Ok(())
}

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
        command_failed: false,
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
    assert_eq!(failure.exit_code(), ExitCode::from(130));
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

#[trace("FR-207-AC-1")]
#[test]
fn a_power_result_without_its_exact_terminal_event_is_refused() {
    let finished = |code| {
        let mut events = AppEvents::default();
        events.emit(ClusterEvent::Finished(ClusterCompletion::Power(
            PowerCompletion {
                nodes: Vec::new(),
                api_ready: None,
                code,
            },
        )));
        events
    };
    let outcome = Ok(PowerReport::default());
    assert!(super::validate_power_completion(&finished(None), &outcome).is_ok());
    for events in [AppEvents::default(), finished(Some(ErrorCode::Failed))] {
        assert!(super::validate_power_completion(&events, &outcome).is_err());
    }
}
