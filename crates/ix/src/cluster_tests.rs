// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Lifecycle routes over a disposable synthetic kind provider.

use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::ArgMatches;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_cluster::{
    ApiConnection, ApiReadiness, Cluster, CommandRequest, CommandResult, Context, Environment,
    Error, ErrorCode, Executor, Program, Target,
};
use ix_trace_rs::trace;
use serde_json::json;

use super::{InvocationOutput, ListingRow, Route, perform, render_power_failure};
use crate::diagnostics::HostError;
use crate::dispatch::{BaseDistribution, BuiltinRoute, OptionalRoute, Providers};
use crate::terminal::Terminal;

const NAME: &str = "fixture";
const CONTROL: &str = "fixture-control-plane";
const WORKER: &str = "fixture-worker";

/// One synthetic kind cluster with a running control plane and a stopped worker.
pub(crate) struct SyntheticKind {
    present: Cell<bool>,
    worker_running: Cell<bool>,
    refuse_worker: bool,
    kubeconfig: Kubeconfig,
    readiness: ApiReadiness,
    started: Instant,
    paused: Cell<Duration>,
    deletions: Cell<usize>,
    unexpected: RefCell<Vec<String>>,
}

#[derive(Clone, Copy)]
enum Kubeconfig {
    Available,
    Failed,
    TimedOut,
}

impl Default for SyntheticKind {
    fn default() -> Self {
        Self {
            present: Cell::new(true),
            worker_running: Cell::new(false),
            refuse_worker: false,
            kubeconfig: Kubeconfig::Available,
            readiness: ApiReadiness::Ready,
            started: Instant::now(),
            paused: Cell::new(Duration::ZERO),
            deletions: Cell::new(0),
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
        let bound = Cluster::connect(
            self,
            Target::try_new(Some(OsStr::new(NAME)))?,
            Environment {
                docker_context: None,
                docker_host: Some(OsStr::new("unix:///unreachable-fixture.sock")),
                kubeconfig: None,
                lock_root,
            },
        )?;
        perform(route, args, output, &bound, self)
    }

    /// Named kind deletions observed by the provider.
    pub(crate) fn deletions(&self) -> usize {
        self.deletions.get()
    }

    fn container(name: &str, id: &str, running: bool) -> serde_json::Value {
        json!({
            "Id": id.repeat(64),
            "Name": format!("/{name}"),
            "Config": {"Labels": {"io.x-k8s.kind.cluster": NAME}},
            "State": {"Running": running},
        })
    }

    fn client_config() -> serde_json::Value {
        json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{"name": NAME, "cluster": {
                "server": "https://127.0.0.1:54321", "certificate-authority-data": "VEFSR0VU",
            }}],
            "contexts": [{"name": "kind-fixture", "context": {"cluster": NAME, "user": "admin"}}],
            "users": [{"name": "admin", "user": {"token": "synthetic-token"}}],
            "current-context": "unrelated",
        })
    }
}

fn reply(code: i32, stdout: impl Into<Vec<u8>>) -> CommandResult {
    CommandResult {
        code: Some(code),
        stdout: stdout.into(),
    }
}

impl Executor for SyntheticKind {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        let args: Vec<_> = request
            .args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect();
        let args: Vec<_> = args.iter().map(AsRef::as_ref).collect();
        let worker = "b".repeat(64);
        Ok(match (request.program, args.as_slice()) {
            (Program::Docker, ["info", ..]) => reply(0, "fixture-daemon"),
            (Program::Docker, ["inspect", ..]) => reply(
                0,
                json!([
                    Self::container(CONTROL, "a", true),
                    Self::container(WORKER, "b", self.worker_running.get()),
                ])
                .to_string(),
            ),
            (Program::Docker, ["start", "--", id]) if *id == worker => {
                self.worker_running.set(!self.refuse_worker);
                reply(i32::from(self.refuse_worker), "")
            }
            (Program::Kind, ["get", "clusters"]) => reply(
                0,
                if self.present.get() {
                    "fixture\nneighbor\n"
                } else {
                    "neighbor\n"
                },
            ),
            (Program::Kind, ["get", "nodes", "--name", NAME]) => {
                reply(0, format!("{CONTROL}\n{WORKER}\n"))
            }
            (Program::Kind, ["get", "kubeconfig", "--name", NAME]) => match self.kubeconfig {
                Kubeconfig::Available => reply(0, Self::client_config().to_string()),
                Kubeconfig::Failed => reply(1, ""),
                Kubeconfig::TimedOut => {
                    return Err(Error::new(ErrorCode::Timeout, "Synthetic kind timeout."));
                }
            },
            (Program::Kubectl, ["config", "view", ..]) => {
                reply(0, Self::client_config().to_string())
            }
            (Program::Kind, ["delete", "cluster", "--name", NAME]) => {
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
        assert_eq!(context.name(), "kind-fixture");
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
        _route: BuiltinRoute<'_>,
        args: &ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        self.kind.run(Route::Start, args, output, self.lock_root)
    }

    fn entrypoint(&self, _route: OptionalRoute) -> Option<&Path> {
        None
    }
}

struct Outcome {
    exit: ExitCode,
    stdout: String,
    stderr: String,
}

/// Start the synthetic cluster with `tunnel.autoStart` stored in an isolated config root.
fn start(kind: &SyntheticKind, auto_start: bool) -> Result<Outcome, Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let invoke = |providers: &dyn Fn(&[OsString], &mut Vec<u8>, &mut Vec<u8>) -> ExitCode,
                  route: &[&str]| {
        let mut args = vec![
            OsString::from("ix"),
            "--no-project-config".into(),
            "--config-root".into(),
            root.path().into(),
        ];
        args.extend(route.iter().map(OsString::from));
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let exit = providers(&args, &mut stdout, &mut stderr);
        (exit, stdout, stderr)
    };
    let terminal = Terminal::piped();
    let (exit, _, stderr) = invoke(
        &|args, stdout, stderr| {
            crate::execute(args, &BaseDistribution::new(), stdout, stderr, &terminal)
        },
        &[
            "config",
            "set",
            "local",
            "tunnel.autoStart",
            if auto_start { "true" } else { "false" },
        ],
    );
    assert_eq!(
        exit,
        ExitCode::SUCCESS,
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    let lock_root = root.path().join("locks");
    let route = SyntheticRoute {
        kind,
        lock_root: &lock_root,
    };
    let (exit, stdout, stderr) = invoke(
        &|args, stdout, stderr| crate::execute(args, &route, stdout, stderr, &terminal),
        &["local", "cluster", "start"],
    );
    assert_eq!(*kind.unexpected.borrow(), [] as [String; 0]);
    Ok(Outcome {
        exit,
        stdout: String::from_utf8(stdout)?,
        stderr: String::from_utf8(stderr)?,
    })
}

#[test]
#[trace("FR-053-AC-3", "FR-068-AC-5")]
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
        assert_eq!(
            outcome
                .stderr
                .matches("Tunnel auto-start is unavailable in this installation.")
                .count(),
            usize::from(auto_start),
            "{}",
            outcome.stderr
        );
    }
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
        assert!(!outcome.stderr.contains("Tunnel auto-start"));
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
