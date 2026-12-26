// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Rollout details and restart evidence from controller and pod snapshots.

use ix_cluster::workload::current_pods;
use ix_trace_rs::trace;
use serde_json::{Value, json};

use crate::rollout::{restart_evidence, restart_value, rollout};
use crate::{RestartEvidence, RolloutDetail};

fn controller(status: &Value) -> Value {
    json!({
        "kind": "Deployment",
        "metadata": {"generation": 2, "annotations": {"deployment.kubernetes.io/revision": "5"}},
        "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "demo"}}},
        "status": status,
    })
}

fn pod(status: &Value) -> Value {
    json!({"metadata": {"name": "demo"}, "spec": {"nodeName": "node"}, "status": status})
}

#[test]
#[trace("FR-162-AC-2")]
fn each_snapshot_has_its_own_detail() {
    let unfinished = controller(&json!({"observedGeneration": 2, "readyReplicas": 1}));
    let detail = |pods: &[&Value]| rollout(&unfinished, pods).detail;
    let initial = pod(
        &json!({"initContainerStatuses": [{"ready": false, "started": false}],
        "containerStatuses": [{"ready": false}]}),
    );
    let sidecar = pod(
        &json!({"initContainerStatuses": [{"ready": false, "started": true}],
        "containerStatuses": [{"ready": false}]}),
    );
    let ready = pod(&json!({"containerStatuses": [{"ready": true}]}));
    let failed = pod(&json!({"containerStatuses": [
        {"ready": false, "state": {"waiting": {"reason": "ImagePullBackOff"}}},
    ]}));
    let unscheduled = json!({"spec": {}, "status": {}});
    assert_eq!(detail(&[]), RolloutDetail::Scheduling);
    assert_eq!(detail(&[&unscheduled]), RolloutDetail::Scheduling);
    assert_eq!(detail(&[&ready, &initial]), RolloutDetail::Initializing);
    assert_eq!(detail(&[&ready, &sidecar]), RolloutDetail::Starting);
    assert_eq!(detail(&[&ready]), RolloutDetail::Settling);
    assert_eq!(
        detail(&[&ready, &failed]),
        RolloutDetail::Failed("ImagePullBackOff")
    );
    let state = rollout(&unfinished, &[&ready]);
    assert_eq!((state.ready, state.total), (1, 2));

    let complete = json!({"observedGeneration": 2, "replicas": 2, "readyReplicas": 2,
        "updatedReplicas": 2, "availableReplicas": 2});
    assert_eq!(
        rollout(&controller(&complete), &[]).detail,
        RolloutDetail::Ready
    );
    // Healthy pods of the former specification are no evidence.
    let mut former = complete;
    former["observedGeneration"] = 1.into();
    assert_eq!(
        rollout(&controller(&former), &[]).detail,
        RolloutDetail::Scheduling
    );
    let expired = controller(&json!({"observedGeneration": 2,
        "conditions": [{"type": "Progressing", "reason": "ProgressDeadlineExceeded"}]}));
    assert_eq!(
        rollout(&expired, &[]).detail,
        RolloutDetail::Failed("ProgressDeadlineExceeded")
    );
}

#[test]
#[trace("FR-162-AC-2")]
fn only_pods_of_the_current_revision_count() {
    let set = |revision: &str, hash: &str| {
        json!({"metadata": {"annotations": {"deployment.kubernetes.io/revision": revision},
            "labels": {"pod-template-hash": hash}}})
    };
    let pod = |hash: &str, deleted: bool| {
        let mut pod = json!({"metadata": {"labels": {"pod-template-hash": hash}}});
        if deleted {
            pod["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
        }
        pod
    };
    let workload = controller(&json!({"observedGeneration": 2}));
    let pods = [pod("old", false), pod("new", false), pod("new", true)];
    let current = current_pods(&workload, &[set("4", "old"), set("5", "new")], &pods);
    assert_eq!(current, [&pods[1]]);
    let unread = controller(&json!({"observedGeneration": 1}));
    assert_eq!(
        current_pods(&unread, &[set("5", "old")], &pods),
        [] as [&Value; 0]
    );
}

#[test]
#[trace("FR-110-AC-3", "FR-110-AC-5")]
fn restart_evidence_needs_the_exact_revision_and_image() {
    let live = |value: Option<&str>| {
        json!({"spec": {"template": {"metadata": {"annotations":
            value.map(|value| json!({"ix.agent-ix.org/restarted": value}))}}}})
    };
    let evidence = |value: Option<&str>, revision, installed| {
        restart_evidence(&live(value), revision, "image", installed)
    };
    let exact = restart_value(3, "image");
    for (value, revision, installed, expected) in [
        (Some(exact.as_str()), 3, None, RestartEvidence::Complete),
        (Some("3.other"), 3, None, RestartEvidence::Missing),
        (Some("2.image"), 3, None, RestartEvidence::Missing),
        (Some("4.image"), 3, None, RestartEvidence::Ambiguous),
        (Some("broken"), 3, None, RestartEvidence::Ambiguous),
        (None, 3, Some("image"), RestartEvidence::Missing),
        (None, 1, Some("image"), RestartEvidence::Complete),
        (None, 1, Some("other"), RestartEvidence::Missing),
        (None, 1, None, RestartEvidence::Missing),
    ] {
        assert_eq!(evidence(value, revision, installed), expected, "{value:?}");
    }
}
