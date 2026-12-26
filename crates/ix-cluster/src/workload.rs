// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! What a controller and its pods state about one rollout (FR-111, FR-162 and FR-210).
//!
//! Apply and local status read the same rules, so they cannot disagree about a workload.

use serde_json::Value;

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

/// Pod counts of one controller and whether it confirmed its rollout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Progress {
    /// Ready pods.
    pub ready: u64,
    /// Pods that the controller wants.
    pub total: u64,
    /// Whether the controller confirmed the present specification.
    pub finished: bool,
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

fn items<'v>(object: &'v Value, pointer: &str) -> impl Iterator<Item = &'v Value> {
    object
        .pointer(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// Read the pod counts of a controller and whether it confirmed its rollout.
#[must_use]
pub fn progress(workload: &Value) -> Progress {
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
    Progress {
        ready,
        total,
        finished: is_observed(workload) && finished,
    }
}

/// The reason that Kubernetes reported when the rollout cannot finish without a change.
#[must_use]
pub fn terminal_reason(workload: &Value, pods: &[&Value]) -> Option<&'static str> {
    pods.iter()
        .flat_map(|pod| {
            items(pod, "/status/initContainerStatuses")
                .chain(items(pod, "/status/containerStatuses"))
        })
        .filter_map(|container| text(container, "/state/waiting/reason"))
        .find_map(|reason| TERMINAL.into_iter().find(|terminal| *terminal == reason))
        .or_else(|| {
            items(workload, "/status/conditions")
                .any(|condition| {
                    is_observed(workload) && text(condition, "/reason") == Some(DEADLINE)
                })
                .then_some(DEADLINE)
        })
}

/// Pods of the controller's current revision, without pods that are going away.
///
/// `replica_sets` and `pods` are the objects that the selector of the controller gives. Only a
/// Deployment needs the replica sets.
#[must_use]
pub fn current_pods<'s, 'v>(
    workload: &Value,
    replica_sets: impl IntoIterator<Item = &'s Value>,
    pods: impl IntoIterator<Item = &'v Value>,
) -> Vec<&'v Value> {
    const HASH: &str = "/metadata/labels/pod-template-hash";
    const REVISION: &str = "/metadata/annotations/deployment.kubernetes.io~1revision";
    if !is_observed(workload) {
        // These pods belong to the former specification.
        return Vec::new();
    }
    let wanted = match text(workload, "/kind") {
        Some("Deployment") => replica_sets
            .into_iter()
            .find(|set| {
                text(set, REVISION).is_some() && text(set, REVISION) == text(workload, REVISION)
            })
            .and_then(|set| Some((HASH, text(set, HASH)?))),
        Some("StatefulSet") => text(workload, "/status/updateRevision")
            .map(|revision| ("/metadata/labels/controller-revision-hash", revision)),
        _ => None,
    };
    pods.into_iter()
        .filter(|pod| pod.pointer("/metadata/deletionTimestamp").is_none())
        .filter(|pod| wanted.is_none_or(|(label, value)| text(pod, label) == Some(value)))
        .collect()
}
