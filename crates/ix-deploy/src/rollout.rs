// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Derive rollout state from observed controllers and pods (FR-111 and FR-162).

use ix_cluster::workload::{Progress, current_pods, progress, terminal_reason};
use ix_cluster::{ReleaseDegraded, ReleaseState};
use ix_trace_rs::implements;
use serde_json::Value;

use crate::kube::{Kube, fields};
use crate::{DeployError, ObjectKey, RestartEvidence};

/// Pod template annotation that records a completed restart.
pub(crate) const RESTART: &str = "ix.agent-ix.org/restarted";

/// What an unfinished or finished rollout waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RolloutDetail {
    /// No pod is scheduled.
    Scheduling,
    /// An init container runs.
    Initializing,
    /// A container starts.
    Starting,
    /// All containers are ready and the controller has not confirmed the rollout.
    Settling,
    /// The controller confirmed the rollout.
    Ready,
    /// The rollout cannot finish, with the reason that Kubernetes reported.
    Failed(&'static str),
}

/// One observed rollout state with its pod counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rollout {
    /// Ready pods.
    pub ready: u64,
    /// Pods that the controller wants.
    pub total: u64,
    /// Present state.
    pub detail: RolloutDetail,
}

impl Rollout {
    /// The release state that this workload proves.
    #[must_use]
    #[implements("FR-210-AC-1")]
    pub const fn state(self) -> ReleaseState {
        let reason = match self.detail {
            RolloutDetail::Ready if self.total > 0 => return ReleaseState::Ready {},
            RolloutDetail::Ready => ReleaseDegraded::ScaledToZero,
            RolloutDetail::Failed(_) => ReleaseDegraded::WorkloadFailed,
            RolloutDetail::Scheduling
            | RolloutDetail::Initializing
            | RolloutDetail::Starting
            | RolloutDetail::Settling => ReleaseDegraded::WorkloadPending,
        };
        ReleaseState::Degraded { reason }
    }
}

fn text<'v>(object: &'v Value, pointer: &str) -> Option<&'v str> {
    object.pointer(pointer).and_then(Value::as_str)
}

/// Read what one live workload states, with its pods while the rollout is not finished.
///
/// Without a plain pod selector, the controller alone states the rollout.
pub(crate) fn observe(
    kube: Kube<'_>,
    workload: &ObjectKey,
    live: &Value,
) -> Result<Rollout, DeployError> {
    let selector = match selector(live) {
        Some(selector) if !is_finished(live) => selector,
        _ => return Ok(rollout(live, &[])),
    };
    let Some(namespace) = workload.namespace() else {
        return Ok(rollout(live, &[]));
    };
    let sets = if workload.kind() == "Deployment" {
        let path = format!("/apis/apps/v1/namespaces/{namespace}/replicasets");
        kube.list(&path, Some(&selector))?
    } else {
        Vec::new()
    };
    let path = format!("/api/v1/namespaces/{namespace}/pods");
    let pods = kube.list(&path, Some(&selector))?;
    Ok(rollout(live, &current_pods(live, &sets, &pods)))
}

/// Whether the controller alone decides the state, so no pod must be read.
fn is_finished(workload: &Value) -> bool {
    progress(workload).finished
}

/// Derive one state from a controller and the pods of its current revision.
#[implements("FR-162-AC-2")]
pub(crate) fn rollout(workload: &Value, pods: &[&Value]) -> Rollout {
    let Progress {
        ready,
        total,
        finished,
    } = progress(workload);
    let detail = if finished {
        RolloutDetail::Ready
    } else if let Some(reason) = terminal_reason(workload, pods) {
        RolloutDetail::Failed(reason)
    } else if pods.is_empty() || pods.iter().any(|pod| text(pod, "/spec/nodeName").is_none()) {
        RolloutDetail::Scheduling
    } else if pods.iter().any(|pod| initializes(pod)) {
        RolloutDetail::Initializing
    } else if pods.iter().any(|pod| !is_ready(pod)) {
        RolloutDetail::Starting
    } else {
        RolloutDetail::Settling
    };
    Rollout {
        ready,
        total,
        detail,
    }
}

fn containers<'v>(pod: &'v Value, list: &str) -> impl Iterator<Item = &'v Value> {
    pod.get("status")
        .into_iter()
        .flat_map(move |status| fields(status, list))
}

fn initializes(pod: &Value) -> bool {
    containers(pod, "initContainerStatuses").any(|container| {
        container.get("ready") != Some(&true.into())
            // A sidecar init container is started and may stay unready.
            && container.get("started") != Some(&true.into())
    })
}

fn is_ready(pod: &Value) -> bool {
    let mut any = false;
    containers(pod, "containerStatuses").all(|container| {
        any = true;
        container.get("ready") == Some(&true.into())
    }) && any
}

/// Label selector of the pods that a controller manages.
fn selector(workload: &Value) -> Option<String> {
    let labels = workload
        .pointer("/spec/selector/matchLabels")?
        .as_object()?;
    let terms = labels
        .iter()
        .map(|(key, value)| Some(format!("{key}={}", value.as_str()?)))
        .collect::<Option<Vec<_>>>()?;
    (!terms.is_empty()).then(|| terms.join(","))
}

/// Exact value of the restart annotation for one revision and image identity.
pub(crate) fn restart_value(revision: u64, image: &str) -> String {
    format!("{revision}.{image}")
}

/// Compare the recorded restart of a workload with the required one.
///
/// `installed` is the image identity that the first revision was installed with.
#[implements("FR-110-AC-3", "FR-110-AC-5")]
pub(crate) fn restart_evidence(
    workload: &Value,
    revision: u64,
    image: &str,
    installed: Option<&str>,
) -> RestartEvidence {
    let recorded = workload
        .pointer("/spec/template/metadata/annotations")
        .and_then(|annotations| annotations.get(RESTART));
    let Some(recorded) = recorded else {
        // The pods of a first install start with the image that was loaded for it.
        return if revision == 1 && installed == Some(image) {
            RestartEvidence::Complete
        } else {
            RestartEvidence::Missing
        };
    };
    let parsed = recorded.as_str().and_then(|recorded| {
        let (number, _) = recorded.split_once('.')?;
        Some((recorded, number.parse::<u64>().ok()?))
    });
    match parsed {
        Some((recorded, _)) if recorded == restart_value(revision, image) => {
            RestartEvidence::Complete
        }
        Some((_, number)) if number <= revision => RestartEvidence::Missing,
        _ => RestartEvidence::Ambiguous,
    }
}
