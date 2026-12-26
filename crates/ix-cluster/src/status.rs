// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The state of the selected cluster and its read-only observation (FR-071 and FR-209).

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use ix_lifecycle::EventSink;
use ix_trace_rs::implements;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::cluster::{PROVIDER_LIMIT, argv, malformed};
use crate::{
    ApiReadiness, Cluster, ClusterCompletion, ClusterEvent, Context, Error, ErrorCode, Executor,
};

/// A value that was read, or the reason that it is missing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Observed<T> {
    /// The observation succeeded.
    Read {
        /// Observed value.
        value: T,
    },
    /// No request was sent, because the cluster state leaves nothing to read.
    NotRead {
        /// State that ended the observation.
        reason: NotReadReason,
    },
    /// The read succeeded, and the objects do not state one value.
    NotStated {
        /// What the objects state instead.
        reason: NotStatedReason,
    },
    /// The read failed.
    Unreadable {
        /// Stable failure category.
        reason: UnreadableReason,
    },
}

impl<T> Observed<T> {
    /// Whether a read of this value failed.
    #[must_use]
    pub const fn failed(&self) -> bool {
        matches!(self, Self::Unreadable { .. })
    }
}

/// Why no request was sent for a value.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotReadReason {
    /// The selected cluster does not exist.
    ClusterAbsent,
    /// No member of the selected cluster runs.
    ClusterHalted,
}

/// Why a successful read gave no value.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotStatedReason {
    /// The observed objects do not state the value.
    NotReported,
    /// The observed objects state more than one value.
    Ambiguous,
}

/// Why a read failed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadableReason {
    /// The cluster or its API could not be verified, so the value was not requested.
    ClusterUnreadable,
    /// The read request failed.
    QueryFailed,
    /// The response could not be decoded.
    Malformed,
}

/// The state of a cluster that a status read reports.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterState {
    /// kind answered and does not list the target.
    Absent,
    /// Every member exists and none runs.
    Halted,
    /// Every observed part is ready.
    Ready,
    /// The cluster exists and at least one observed part is not ready.
    Degraded,
    /// A read failed, so the state is not proved.
    Unknown,
}

/// Whether another process holds the mutation lease of the cluster.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Holder {
    /// No process holds the lease.
    Idle,
    /// Another process holds the lease.
    Held,
    /// The lease could not be checked.
    Unknown,
}

/// One reason for a degraded or unknown cluster.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClusterReason {
    /// The daemon, kind or member evidence failed or contradicts the target.
    MembershipUnreadable {
        /// Stable failure code.
        code: ErrorCode,
    },
    /// The members are proved, and a Kubernetes read failed or was denied.
    ApiUnreadable {
        /// Stable failure code.
        code: ErrorCode,
    },
    /// The Kubernetes API answers and is not ready.
    ApiNotReady {},
    /// The container of a member does not run.
    MemberStopped {
        /// Member name.
        node: String,
    },
    /// A node is not ready, or a member has no node.
    NodeNotReady {
        /// Node name.
        node: String,
    },
    /// At least one pod is unhealthy.
    PodsUnhealthy {},
}

/// One observed node.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NodeStatus {
    /// Kubernetes node name.
    pub name: String,
    /// Role, from the shipped `NoSchedule` convention.
    pub control_plane: bool,
    /// Whether the Ready condition is True.
    pub ready: bool,
    /// Creation time.
    pub created_at: Timestamp,
}

/// Kubernetes pod phase.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum PodPhase {
    /// The pod waits for its containers.
    Pending,
    /// At least one container runs.
    Running,
    /// Every container ended with success.
    Succeeded,
    /// A container ended with a failure.
    Failed,
    /// Kubernetes reports no known phase.
    Unknown,
}

impl PodPhase {
    fn reported(phase: Option<&str>) -> Self {
        match phase {
            Some("Pending") => Self::Pending,
            Some("Running") => Self::Running,
            Some("Succeeded") => Self::Succeeded,
            Some("Failed") => Self::Failed,
            _ => Self::Unknown,
        }
    }

    /// The Kubernetes spelling of this phase.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Unknown => "Unknown",
        }
    }
}

/// Why a pod is unhealthy.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PodReason {
    /// The phase is neither `Running` nor `Succeeded`.
    NotRunning,
    /// The pod runs and its Ready condition is not True.
    NotReady,
    /// The pod runs and reports no Ready condition.
    Unreported,
    /// The pod is being deleted.
    Terminating,
}

impl PodReason {
    /// The spelling of this reason in reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotRunning => "not_running",
            Self::NotReady => "not_ready",
            Self::Unreported => "unreported",
            Self::Terminating => "terminating",
        }
    }
}

/// One unhealthy pod.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UnhealthyPod {
    /// Kubernetes namespace.
    pub namespace: String,
    /// Kubernetes pod name.
    pub name: String,
    /// Kubernetes phase.
    pub phase: PodPhase,
    /// Why the pod is unhealthy.
    pub reason: PodReason,
    /// Sum of observed container restarts.
    pub restarts: u64,
}

/// The state of the selected cluster with the observations behind it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterStatus {
    /// Kind cluster name.
    pub name: String,
    /// Proved state.
    pub state: ClusterState,
    /// Holder of the mutation lease.
    pub holder: Holder,
    /// Every reason for a degraded or unknown state.
    pub reasons: Vec<ClusterReason>,
    /// Observed nodes.
    pub nodes: Observed<Vec<NodeStatus>>,
    /// Observed unhealthy pods.
    pub unhealthy_pods: Observed<Vec<UnhealthyPod>>,
}

impl ClusterStatus {
    /// Report a target whose provider or membership could not be verified.
    #[must_use]
    pub fn unverified(name: impl Into<String>, holder: Holder, code: ErrorCode) -> Self {
        let reason = UnreadableReason::ClusterUnreadable;
        Self {
            name: name.into(),
            state: ClusterState::Unknown,
            holder,
            reasons: vec![ClusterReason::MembershipUnreadable { code }],
            nodes: Observed::Unreadable { reason },
            unhealthy_pods: Observed::Unreadable { reason },
        }
    }

    fn not_read(name: &str, holder: Holder, state: ClusterState, reason: NotReadReason) -> Self {
        Self {
            name: name.to_owned(),
            state,
            holder,
            reasons: Vec::new(),
            nodes: Observed::NotRead { reason },
            unhealthy_pods: Observed::NotRead { reason },
        }
    }

    /// Whether every read of this status succeeded.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.state != ClusterState::Unknown && self.holder != Holder::Unknown
    }
}

/// The bytes of one Kubernetes list, or the code of the failed request.
pub(crate) type Response = Result<Vec<u8>, ErrorCode>;

/// One cluster observation with what a read of its apps needs.
pub(crate) struct Probe {
    pub(crate) status: ClusterStatus,
    /// Verified context and pod list. Absent when no request can be sent.
    pub(crate) api: Option<(Context, Response)>,
}

impl From<ClusterStatus> for Probe {
    fn from(status: ClusterStatus) -> Self {
        Self { status, api: None }
    }
}

/// Keep an interruption as an error and turn each other failure into its code.
fn settled<T>(result: Result<T, Error>) -> Result<Result<T, ErrorCode>, Error> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(error) if error.code() == ErrorCode::Interrupted => Err(error),
        Err(error) => Ok(Err(error.code())),
    }
}

impl<E: Executor> Cluster<'_, E> {
    /// Observe the state of the selected cluster. A failed read is part of the status.
    ///
    /// # Errors
    /// Returns only an interruption.
    #[implements("FR-071-AC-1", "FR-071-AC-2", "FR-071-AC-3")]
    pub fn status(&self) -> Result<ClusterStatus, Error> {
        Ok(self.probe()?.status)
    }

    /// Read cluster status, emitting only the completed report or stable error code.
    ///
    /// # Errors
    /// Returns the same error as [`Self::status`].
    pub fn status_with_events(
        &self,
        events: &mut impl EventSink<ClusterEvent>,
    ) -> Result<ClusterStatus, Error> {
        let result = self.status();
        events.emit(ClusterEvent::Finished(ClusterCompletion::Status(
            result.as_ref().cloned().map_err(Error::code),
        )));
        result
    }

    /// Read one Kubernetes list under a verified context.
    ///
    /// # Errors
    /// Returns only an interruption.
    pub(crate) fn read_list<const N: usize>(
        &self,
        context: &Context,
        args: [&str; N],
    ) -> Result<Response, Error> {
        settled(self.kube(context, &argv(args), &[], PROVIDER_LIMIT))
    }

    #[implements("FR-209-AC-1", "FR-209-AC-2", "FR-209-AC-3")]
    pub(crate) fn probe(&self) -> Result<Probe, Error> {
        let name = self.target().name();
        let holder = self.holder();
        let instance = match settled(self.observe())? {
            Ok(Some(instance)) => instance,
            Ok(None) => {
                let (state, reason) = (ClusterState::Absent, NotReadReason::ClusterAbsent);
                return Ok(ClusterStatus::not_read(name, holder, state, reason).into());
            }
            Err(code) => return Ok(ClusterStatus::unverified(name, holder, code).into()),
        };
        if instance.powers().all(|(_, running)| !running) {
            let (state, reason) = (ClusterState::Halted, NotReadReason::ClusterHalted);
            return Ok(ClusterStatus::not_read(name, holder, state, reason).into());
        }
        let mut reasons: Vec<_> = instance
            .powers()
            .filter(|(_, running)| !running)
            .map(|(node, _)| ClusterReason::MemberStopped {
                node: node.to_owned(),
            })
            .collect();
        let context = match settled(self.context())? {
            Ok(context) => context,
            Err(code) => {
                reasons.push(ClusterReason::ApiUnreadable { code });
                let status = ClusterStatus {
                    reasons,
                    ..ClusterStatus::unverified(name, holder, code)
                };
                return Ok(status.into());
            }
        };
        match settled(self.executor.api_readiness(&context, PROVIDER_LIMIT))? {
            Ok(ApiReadiness::Ready) => {}
            Ok(ApiReadiness::Pending) => reasons.push(ClusterReason::ApiNotReady {}),
            Ok(ApiReadiness::Forbidden) => reasons.push(ClusterReason::ApiUnreadable {
                code: ErrorCode::ApiDenied,
            }),
            Err(code) => reasons.push(ClusterReason::ApiUnreadable { code }),
        }
        let nodes = self.read_list(&context, ["get", "nodes", "-o", "json"])?;
        let nodes = observed(&nodes, nodes_of, &mut reasons);
        if let Observed::Read { value } = &nodes {
            let ready: BTreeSet<_> = value
                .iter()
                .filter(|node| node.ready)
                .map(|node| node.name.as_str())
                .collect();
            let expected: BTreeSet<_> = instance
                .powers()
                .map(|(member, _)| member)
                .chain(value.iter().map(|node| node.name.as_str()))
                .collect();
            reasons.extend(
                expected
                    .difference(&ready)
                    .map(|node| ClusterReason::NodeNotReady {
                        node: (*node).to_owned(),
                    }),
            );
        }
        let pods = self.read_list(&context, ["get", "pods", "-A", "-o", "json"])?;
        let unhealthy_pods = observed(&pods, unhealthy_of, &mut reasons);
        if matches!(&unhealthy_pods, Observed::Read { value } if !value.is_empty()) {
            reasons.push(ClusterReason::PodsUnhealthy {});
        }
        let unread = |reason: &ClusterReason| matches!(reason, ClusterReason::ApiUnreadable { .. });
        let state = if reasons.iter().any(unread) {
            ClusterState::Unknown
        } else if reasons.is_empty() {
            ClusterState::Ready
        } else {
            ClusterState::Degraded
        };
        Ok(Probe {
            status: ClusterStatus {
                name: name.to_owned(),
                state,
                holder,
                reasons,
                nodes,
                unhealthy_pods,
            },
            api: Some((context, pods)),
        })
    }
}

/// Decode one response, or record why it proves nothing.
fn observed<T>(
    response: &Response,
    decode: impl FnOnce(&[u8]) -> Result<T, Error>,
    reasons: &mut Vec<ClusterReason>,
) -> Observed<T> {
    let (reason, code) = match response {
        Ok(bytes) => match decode(bytes) {
            Ok(value) => return Observed::Read { value },
            Err(error) => (UnreadableReason::Malformed, error.code()),
        },
        Err(code) => (UnreadableReason::QueryFailed, *code),
    };
    let failure = ClusterReason::ApiUnreadable { code };
    if !reasons.contains(&failure) {
        reasons.push(failure);
    }
    Observed::Unreadable { reason }
}

fn nodes_of(bytes: &[u8]) -> Result<Vec<NodeStatus>, Error> {
    let nodes: List<Node> = serde_json::from_slice(bytes).map_err(|_| malformed())?;
    Ok(nodes
        .items
        .into_iter()
        .map(|node| NodeStatus {
            name: node.metadata.name,
            control_plane: node
                .spec
                .taints
                .iter()
                .any(|taint| taint.effect == "NoSchedule"),
            ready: is_ready(&node.status.conditions) == Some(true),
            created_at: node.metadata.creation_timestamp,
        })
        .collect())
}

fn unhealthy_of(bytes: &[u8]) -> Result<Vec<UnhealthyPod>, Error> {
    let pods: List<Pod> = serde_json::from_slice(bytes).map_err(|_| malformed())?;
    let mut unhealthy = Vec::new();
    for pod in pods.items {
        let phase = PodPhase::reported(pod.status.phase.as_deref());
        let reason = match (phase, is_ready(&pod.status.conditions)) {
            (PodPhase::Succeeded, _) | (PodPhase::Running, Some(true)) => continue,
            _ if pod.metadata.deletion_timestamp.is_some() => PodReason::Terminating,
            (PodPhase::Running, Some(false)) => PodReason::NotReady,
            (PodPhase::Running, None) => PodReason::Unreported,
            (PodPhase::Pending | PodPhase::Failed | PodPhase::Unknown, _) => PodReason::NotRunning,
        };
        let restarts = pod
            .status
            .container_statuses
            .iter()
            .try_fold(0_u64, |sum, status| sum.checked_add(status.restart_count))
            .ok_or_else(malformed)?;
        unhealthy.push(UnhealthyPod {
            namespace: pod.metadata.namespace,
            name: pod.metadata.name,
            phase,
            reason,
            restarts,
        });
    }
    Ok(unhealthy)
}

/// The Ready condition, or nothing when the object reports none.
fn is_ready(conditions: &[Condition]) -> Option<bool> {
    conditions
        .iter()
        .find(|condition| condition.kind == "Ready")
        .map(|condition| condition.status == "True")
}

pub(crate) fn internal_ip(nodes: &[u8]) -> Result<Option<IpAddr>, Error> {
    let nodes: List<Node> = serde_json::from_slice(nodes).map_err(|_| malformed())?;
    let address = nodes
        .items
        .iter()
        .flat_map(|node| &node.status.addresses)
        .find(|address| address.get("type").is_some_and(|kind| kind == "InternalIP"))
        .and_then(|address| address.get("address"));
    address
        .map(|address| address.parse().map_err(|_| malformed()))
        .transpose()
}

#[derive(Deserialize)]
struct List<T> {
    items: Vec<T>,
}

#[derive(Deserialize)]
struct Node {
    metadata: NodeMetadata,
    #[serde(default)]
    spec: NodeSpec,
    status: NodeConditions,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeMetadata {
    name: String,
    creation_timestamp: Timestamp,
}

#[derive(Deserialize, Default)]
struct NodeSpec {
    #[serde(default)]
    taints: Vec<Taint>,
}

#[derive(Deserialize)]
struct Taint {
    effect: String,
}

#[derive(Deserialize)]
struct NodeConditions {
    #[serde(default)]
    conditions: Vec<Condition>,
    #[serde(default)]
    addresses: Vec<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct Condition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
}

#[derive(Deserialize)]
struct Pod {
    metadata: PodMetadata,
    status: PodConditions,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodMetadata {
    name: String,
    namespace: String,
    deletion_timestamp: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodConditions {
    phase: Option<String>,
    #[serde(default)]
    conditions: Vec<Condition>,
    #[serde(default)]
    container_statuses: Vec<ContainerStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContainerStatus {
    restart_count: u64,
}
