// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local operations that a granted module may request (FR-163).

use std::ffi::OsString;
use std::num::NonZeroU32;
use std::process::ExitCode;
use std::sync::Arc;

use clap::ArgMatches;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_cluster::{ClusterState, Error, ErrorCode, NodeStatus, Observed, UnhealthyPod};
use ix_deploy::{HaltOutcome, Outcome, ReleaseKey, ReleaseName};
use ix_discovery::{Chart, ChartChange, DiscoveryMode, Namespace};
use ix_marketplace::execution::{
    OperationCompletion, OperationGrant, OperationProvider, PreparedOperation,
};
use ix_module::protocol::{BrokerFailure, JsonObject, Operation, OperationName};
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use super::{Inputs, Selected, Systems, catalog, halt, live};
use crate::diagnostics::HostError;
use crate::dispatch::InvocationOutput;
use crate::terminal::Terminal;

/// The local cluster and the chart registry that the invocation selects.
pub(crate) const AUDIENCE: &str = "ix-local";
const MAX_SERVICES: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    List,
    Refresh,
    Status,
    Up,
    Halt,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::List,
        Self::Refresh,
        Self::Status,
        Self::Up,
        Self::Halt,
    ];

    const fn operation(self) -> &'static str {
        match self {
            Self::List => "ix.local.list",
            Self::Refresh => "ix.local.refresh",
            Self::Status => "ix.local.status",
            Self::Up => "ix.local.up",
            Self::Halt => "ix.local.halt",
        }
    }

    const fn route(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Refresh => "refresh",
            Self::Status => "status",
            Self::Up => "up",
            Self::Halt => "halt",
        }
    }
}

/// One versioned operation, which runs the canonical handler of its command.
pub(crate) struct LocalOperation<S> {
    operation: Operation,
    kind: Kind,
    systems: Arc<S>,
    /// Program name and the options that select the state of this invocation.
    host: Vec<OsString>,
}

/// Every local operation with the state that `args` select.
#[implements("FR-163-AC-1")]
pub(crate) fn local_operations<S>(systems: &Arc<S>, args: &[OsString]) -> Vec<LocalOperation<S>> {
    let (config_root, no_project) = crate::installed::global_options(args);
    let mut host = vec!["ix".into()];
    if let Some(root) = config_root {
        host.extend(["--config-root".into(), root]);
    }
    if no_project {
        host.push("--no-project-config".into());
    }
    Kind::ALL
        .into_iter()
        .filter_map(|kind| {
            Some(LocalOperation {
                operation: Operation {
                    name: OperationName::try_new(kind.operation()).ok()?,
                    version: NonZeroU32::MIN,
                },
                kind,
                systems: Arc::clone(systems),
                host: host.clone(),
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParameters {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Services {
    services: Vec<String>,
    namespace: Option<String>,
}

impl Services {
    /// Command arguments for validated names, which can carry no option.
    #[implements("FR-163-AC-2")]
    fn arguments(self) -> Option<Vec<OsString>> {
        let named = |name: &String| name != "all" && ReleaseName::try_new(name).is_ok();
        if self.services.is_empty()
            || self.services.len() > MAX_SERVICES
            || !self.services.iter().all(named)
        {
            return None;
        }
        let mut arguments = Vec::new();
        if let Some(namespace) = self.namespace {
            let namespace = Namespace::try_new(&namespace).ok()?;
            arguments.push(format!("--namespace={namespace}").into());
        }
        arguments.push("--".into());
        arguments.extend(self.services.into_iter().map(OsString::from));
        Some(arguments)
    }
}

impl<S: Systems + Send + Sync + 'static> OperationProvider for LocalOperation<S> {
    fn operation(&self) -> &Operation {
        &self.operation
    }

    fn audience(&self) -> &str {
        AUDIENCE
    }

    #[implements("FR-163-AC-2")]
    fn prepare(
        &self,
        parameters: &JsonObject,
    ) -> Result<Box<dyn PreparedOperation + '_>, BrokerFailure> {
        let arguments = match self.kind {
            Kind::List | Kind::Refresh | Kind::Status => parameters
                .decode::<NoParameters>()
                .ok()
                .map(|NoParameters {}| Vec::new()),
            Kind::Up | Kind::Halt => parameters
                .decode::<Services>()
                .ok()
                .and_then(Services::arguments),
        }
        .ok_or(BrokerFailure::InvalidParameters)?;
        let mut args = self.host.clone();
        args.extend(["local", self.kind.route()].map(OsString::from));
        args.extend(arguments);
        Ok(Box::new(Prepared {
            kind: self.kind,
            systems: Arc::clone(&self.systems),
            args,
        }))
    }
}

struct Prepared<S> {
    kind: Kind,
    systems: Arc<S>,
    args: Vec<OsString>,
}

impl<S: Systems + Send + Sync + 'static> PreparedOperation for Prepared<S> {
    #[implements("FR-163-AC-2", "FR-163-AC-5")]
    fn start(
        self: Box<Self>,
        grant: &OperationGrant,
    ) -> Result<OperationCompletion, BrokerFailure> {
        if grant.secret.is_some() {
            return Err(BrokerFailure::CapabilityDenied);
        }
        Ok(Box::new(move || {
            let args = parse(self.args).ok_or(BrokerFailure::OperationFailed)?;
            // The operator reads the reason from the same command.
            let result = perform(self.kind, &*self.systems, &args)
                .map_err(|_| BrokerFailure::OperationFailed)?;
            JsonObject::try_encode(&result).map_err(|_| BrokerFailure::OperationFailed)
        }))
    }
}

/// Arguments of the selected command.
fn parse(args: Vec<OsString>) -> Option<ArgMatches> {
    let mut parsed = crate::routes::command().try_get_matches_from(args).ok()?;
    while let Some((_, child)) = parsed.remove_subcommand() {
        parsed = child;
    }
    Some(parsed)
}

/// Run the canonical handler with captured streams and project its result.
#[implements("FR-163-AC-3", "FR-163-AC-4", "FR-209-AC-6")]
fn perform<S: Systems>(
    kind: Kind,
    systems: &S,
    args: &ArgMatches,
) -> Result<Projection, HostError> {
    let terminal = Terminal::piped();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut session = terminal.diagnostic_session(&mut stderr, DiagnosticsFormat::default());
    let output = &mut InvocationOutput {
        stdout: &mut stdout,
        renderer: terminal.stdout,
        terminal: &mut session,
        command_failed: false,
    };
    Ok(match kind {
        Kind::List => {
            let found = catalog::discover(systems, args, DiscoveryMode::CacheFirst)?;
            Projection::List {
                deployables: found.charts.iter().map(Deployable::from).collect(),
            }
        }
        Kind::Refresh => {
            let found = catalog::discover(systems, args, DiscoveryMode::Refresh)?;
            Projection::Refresh {
                deployables: found.charts.len(),
                changes: found.changes.iter().map(Change::from).collect(),
            }
        }
        Kind::Status => {
            let status = systems.on_cluster(|_, cluster| Ok(cluster.status()?))?;
            let (
                ClusterState::Ready | ClusterState::Degraded,
                Observed::Read { value: nodes },
                Observed::Read { value: pods },
            ) = (status.state, status.nodes, status.unhealthy_pods)
            else {
                return Err(Error::new(
                    ErrorCode::Unavailable,
                    "The selected cluster has no proved status.",
                )
                .into());
            };
            Projection::Status {
                nodes: nodes.into_iter().map(Node::from).collect(),
                unhealthy_pods: pods.into_iter().map(Pod::from).collect(),
            }
        }
        Kind::Up => {
            let selected = Selected::deployment(systems, args, output)?;
            let inputs = Inputs::resolve(args)?;
            let (exit, reports) =
                live::run(systems, &inputs, &selected, args, output, &mut |_| {})?;
            Projection::Up {
                complete: exit == ExitCode::SUCCESS,
                releases: reports
                    .iter()
                    .map(|report| Release::new(&report.key, report.outcome))
                    .collect(),
            }
        }
        Kind::Halt => {
            let (exit, report) = halt::perform(systems, args, output, &mut |_| {})?;
            Projection::Halt {
                complete: exit == ExitCode::SUCCESS,
                releases: report
                    .releases
                    .iter()
                    .map(|row| Release::new(&row.key, row.outcome))
                    .collect(),
            }
        }
    })
}

/// Everything that a module learns about one operation.
#[derive(Serialize)]
#[serde(untagged)]
enum Projection {
    List {
        deployables: Vec<Deployable>,
    },
    Refresh {
        deployables: usize,
        changes: Vec<Change>,
    },
    Status {
        nodes: Vec<Node>,
        unhealthy_pods: Vec<Pod>,
    },
    Up {
        complete: bool,
        releases: Vec<Release<Outcome>>,
    },
    Halt {
        complete: bool,
        releases: Vec<Release<HaltOutcome>>,
    },
}

#[derive(Serialize)]
struct Release<O> {
    namespace: String,
    name: String,
    outcome: O,
}

impl<O> Release<O> {
    fn new(key: &ReleaseKey, outcome: O) -> Self {
        Self {
            namespace: key.namespace().to_string(),
            name: key.name().as_str().to_owned(),
            outcome,
        }
    }
}

#[derive(Serialize)]
struct Deployable {
    name: String,
    role: &'static str,
    version: String,
    namespace: String,
}

impl From<&Chart> for Deployable {
    fn from(chart: &Chart) -> Self {
        Self {
            name: chart.pin.repository.name().to_owned(),
            role: catalog::role(chart.metadata.role),
            version: chart.pin.version.as_str().to_owned(),
            namespace: chart.metadata.namespace.to_string(),
        }
    }
}

#[derive(Serialize)]
struct Change {
    name: String,
    role: &'static str,
    former: Option<String>,
    current: String,
}

impl From<&ChartChange> for Change {
    fn from(change: &ChartChange) -> Self {
        let current = Deployable::from(&change.current);
        Self {
            name: current.name,
            role: current.role,
            former: change
                .previous
                .as_ref()
                .map(|former| former.version.as_str().to_owned()),
            current: current.version,
        }
    }
}

#[derive(Serialize)]
struct Node {
    name: String,
    control_plane: bool,
    ready: bool,
}

impl From<NodeStatus> for Node {
    fn from(node: NodeStatus) -> Self {
        Self {
            name: node.name,
            control_plane: node.control_plane,
            ready: node.ready,
        }
    }
}

#[derive(Serialize)]
struct Pod {
    namespace: String,
    name: String,
    phase: &'static str,
    restarts: u64,
}

impl From<UnhealthyPod> for Pod {
    fn from(pod: UnhealthyPod) -> Self {
        Self {
            namespace: pod.namespace,
            name: pod.name,
            phase: pod.phase.as_str(),
            restarts: pod.restarts,
        }
    }
}
