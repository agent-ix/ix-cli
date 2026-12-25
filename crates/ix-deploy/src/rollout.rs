// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Derive rollout state from observed controllers and pods (FR-111 and FR-162).

use ix_trace_rs::implements;
use serde_json::Value;

use crate::RestartEvidence;
use crate::kube::fields;

/// Pod template annotation that records a completed restart.
pub(crate) const RESTART: &str = "ix.agent-ix.org/restarted";
/// Waiting reasons from which a container does not recover without a change.
const TERMINAL: [&str; 7] = [
    "CrashLoopBackOff",
    "ImagePullBackOff",
    "ErrImagePull",
    "CreateContainerConfigError",
    "InvalidImageName",
    "RunContainerError",
    "OOMKilled",
];
const DEADLINE: &str = "ProgressDeadlineExceeded";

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

/// Whether the controller already read the present specification.
fn is_observed(workload: &Value) -> bool {
    number(workload, "/status/observedGeneration") >= number(workload, "/metadata/generation")
}

fn number(object: &Value, pointer: &str) -> u64 {
    object
        .pointer(pointer)
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

fn text<'v>(object: &'v Value, pointer: &str) -> Option<&'v str> {
    object.pointer(pointer).and_then(Value::as_str)
}

/// Read the pod counts of a controller and whether it confirmed its rollout.
fn controller(workload: &Value) -> (u64, u64, bool) {
    let status = |name: &str| number(workload, &format!("/status/{name}"));
    let (ready, total, finished) = match text(workload, "/kind") {
        Some("DaemonSet") => {
            let total = status("desiredNumberScheduled");
            (
                status("numberReady"),
                total,
                status("updatedNumberScheduled") >= total && status("numberAvailable") >= total,
            )
        }
        kind => {
            let total = workload
                .pointer("/spec/replicas")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let ready = status("readyReplicas");
            let finished = if kind == Some("StatefulSet") {
                ready >= total
                    && text(workload, "/status/currentRevision")
                        == text(workload, "/status/updateRevision")
            } else {
                status("updatedReplicas") >= total
                    && status("availableReplicas") >= total
                    && status("replicas") <= status("updatedReplicas")
            };
            (ready, total, finished)
        }
    };
    (ready, total, is_observed(workload) && finished)
}

/// Whether the controller alone decides the state, so no pod must be read.
pub(crate) fn is_finished(workload: &Value) -> bool {
    controller(workload).2
}

/// Derive one state from a controller and the pods of its current revision.
#[implements("FR-162-AC-2")]
pub(crate) fn rollout(workload: &Value, pods: &[&Value]) -> Rollout {
    let (ready, total, finished) = controller(workload);
    let detail = if finished {
        RolloutDetail::Ready
    } else if let Some(reason) = terminal(workload, pods) {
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

fn terminal(workload: &Value, pods: &[&Value]) -> Option<&'static str> {
    pods.iter()
        .flat_map(|pod| {
            containers(pod, "initContainerStatuses").chain(containers(pod, "containerStatuses"))
        })
        .filter_map(|container| text(container, "/state/waiting/reason"))
        .find_map(|reason| TERMINAL.into_iter().find(|terminal| *terminal == reason))
        .or_else(|| {
            workload
                .get("status")
                .into_iter()
                .flat_map(|status| fields(status, "conditions"))
                .any(|condition| {
                    is_observed(workload) && text(condition, "/reason") == Some(DEADLINE)
                })
                .then_some(DEADLINE)
        })
}

/// Label selector of the pods that a controller manages.
pub(crate) fn selector(workload: &Value) -> Option<String> {
    let labels = workload
        .pointer("/spec/selector/matchLabels")?
        .as_object()?;
    let terms = labels
        .iter()
        .map(|(key, value)| Some(format!("{key}={}", value.as_str()?)))
        .collect::<Option<Vec<_>>>()?;
    (!terms.is_empty()).then(|| terms.join(","))
}

/// Pods of the controller's current revision, without pods that are going away.
///
/// `replica_sets` is the list that the same selector gives for a Deployment.
pub(crate) fn current_pods<'v>(
    workload: &Value,
    replica_sets: &[Value],
    pods: &'v [Value],
) -> Vec<&'v Value> {
    const HASH: &str = "/metadata/labels/pod-template-hash";
    const REVISION: &str = "/metadata/annotations/deployment.kubernetes.io~1revision";
    if !is_observed(workload) {
        // These pods belong to the former specification.
        return Vec::new();
    }
    let wanted = match text(workload, "/kind") {
        Some("Deployment") => replica_sets
            .iter()
            .find(|set| {
                text(set, REVISION).is_some() && text(set, REVISION) == text(workload, REVISION)
            })
            .and_then(|set| Some((HASH, text(set, HASH)?))),
        Some("StatefulSet") => text(workload, "/status/updateRevision")
            .map(|revision| ("/metadata/labels/controller-revision-hash", revision)),
        _ => None,
    };
    pods.iter()
        .filter(|pod| pod.pointer("/metadata/deletionTimestamp").is_none())
        .filter(|pod| wanted.is_none_or(|(label, value)| text(pod, label) == Some(value)))
        .collect()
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
