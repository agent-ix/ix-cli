// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::*;

fn items(items: &Value) -> Listed<Value> {
    decoded(Ok(json!({ "items": items }).to_string().into_bytes()))
}

/// The member of `value` at `path`, or null.
fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    value.pointer(path).unwrap_or(&Value::Null)
}

/// One Deployment with its replica set and pod. A `waiting` reason is that of its container.
fn deployed(replicas: u64, status: &Value, waiting: Option<&str>) -> Responses {
    let selector = json!({"app.kubernetes.io/instance": "turbine"});
    let labels = json!({"app.kubernetes.io/instance": "turbine", "pod-template-hash": "new"});
    let revision = json!({"meta.helm.sh/release-name": "turbine",
        "deployment.kubernetes.io/revision": "2"});
    let spec = json!({
        "containers": [{"name": "api", "image": "ghcr.io/agent-ix/turbine:1.2.3",
            "env": [{"name": "PASSWORD", "value": "hidden-value"}]}],
        "volumes": [{"persistentVolumeClaim": {"claimName": "data"}}]
    });
    let state = waiting.map_or_else(
        || json!({"running": {}}),
        |reason| json!({"waiting": {"reason": reason}}),
    );
    Responses {
        workloads: items(&json!([{
            "kind": "Deployment",
            "metadata": {"name": "turbine-api", "namespace": "farm", "generation": 1,
                "annotations": revision, "labels": {"helm.sh/chart": "turbine-1.2.3"}},
            "spec": {"replicas": replicas, "selector": {"matchLabels": selector},
                "template": {"metadata": {"labels": selector}, "spec": spec}},
            "status": status
        }])),
        replica_sets: items(&json!([{
            "metadata": {"name": "turbine-api-new", "namespace": "farm", "labels": labels,
                "annotations": revision}
        }])),
        pods: items(&json!([{
            "metadata": {"name": "turbine-api-1", "namespace": "farm", "labels": labels},
            "spec": spec,
            "status": {"containerStatuses": [{"name": "api", "state": state,
                "imageID": "ghcr.io/agent-ix/turbine@sha256:abc"}]}
        }])),
        claims: items(&json!([{
            "metadata": {"name": "data", "namespace": "farm"},
            "status": {"phase": "Bound", "capacity": {"storage": "1Gi"}}
        }])),
        services: items(&json!([{
            "metadata": {"name": "turbine", "namespace": "farm"},
            "spec": {"selector": selector, "ports": [{"port": 80}]}
        }])),
        ingresses: items(&json!([{
            "metadata": {"name": "turbine", "namespace": "farm"},
            "spec": {"rules": [{"host": "turbine.ix.test", "http": {"paths": [
                {"backend": {"service": {"name": "turbine"}}}]}}]}
        }])),
    }
}

fn finished() -> Value {
    json!({"observedGeneration": 1, "replicas": 1, "updatedReplicas": 1,
        "readyReplicas": 1, "availableReplicas": 1})
}

fn rolling() -> Value {
    json!({"observedGeneration": 1, "replicas": 1, "updatedReplicas": 1})
}

fn observed() -> Responses {
    deployed(1, &finished(), None)
}

fn state_of(responses: &Responses) -> Result<Value, serde_json::Error> {
    let report = serde_json::to_value(apps(responses))?;
    Ok(at(&report, "/value/0/state").clone())
}

#[test]
#[trace("FR-190-AC-2", "FR-190-AC-5")]
fn an_observed_app_reports_every_part_and_no_values() -> Result<(), serde_json::Error> {
    let report = serde_json::to_value(apps(&observed()))?;
    assert_eq!(
        *at(&report, "/value/0"),
        json!({
            "name": "turbine", "namespace": "farm",
            "version": {"state": "read", "value": "1.2.3"},
            "images": [{"reference": "ghcr.io/agent-ix/turbine:1.2.3",
                "digest": {"state": "read", "value": "sha256:abc"}}],
            "state": {"state": "ready"},
            "volumes": {"state": "read", "value": [{"claim": "data",
                "phase": {"state": "read", "value": "Bound"},
                "capacity": {"state": "read", "value": "1Gi"}}]},
            "addresses": {"state": "read", "value": [
                {"kind": "ingress", "host": "turbine.ix.test"},
                {"kind": "service", "name": "turbine", "port": 80}]}
        })
    );
    assert!(!report.to_string().contains("hidden-value"));
    Ok(())
}

#[test]
#[trace("FR-190-AC-7")]
fn a_workload_that_selects_by_expressions_reports_its_pods() -> Result<(), serde_json::Error> {
    let expected = serde_json::to_value(apps(&observed()))?;
    let mut responses = observed();
    for workload in responses.workloads.iter_mut().flatten() {
        if let Some(selector) = workload.pointer_mut("/spec/selector") {
            *selector = json!({"matchExpressions": [
                {"key": "app.kubernetes.io/instance", "operator": "In", "values": ["turbine"]},
            ]});
        }
    }
    assert_eq!(serde_json::to_value(apps(&responses))?, expected);
    // A pod outside the expressions is not a pod of the workload.
    for pod in responses.pods.iter_mut().flatten() {
        if let Some(labels) = pod.pointer_mut("/metadata/labels") {
            *labels = json!({"app.kubernetes.io/instance": "other"});
        }
    }
    let report = serde_json::to_value(apps(&responses))?;
    assert_eq!(
        *at(&report, "/value/0/images/0/digest"),
        json!({"state": "not_stated", "reason": "not_reported"})
    );
    Ok(())
}

#[test]
#[trace("FR-190-AC-4")]
fn a_failed_read_marks_its_parts_unreadable() -> Result<(), serde_json::Error> {
    let mut responses = observed();
    responses.pods = Err(UnreadableReason::QueryFailed);
    responses.services = decoded(Ok(b"not json".to_vec()));
    let report = serde_json::to_value(apps(&responses))?;
    let app = at(&report, "/value/0");
    let failed = json!({"state": "unreadable", "reason": "query_failed"});
    assert_eq!(*at(app, "/volumes"), failed);
    assert_eq!(*at(app, "/images/0/digest"), failed);
    assert_eq!(
        *at(app, "/addresses"),
        json!({"state": "unreadable", "reason": "malformed"})
    );

    responses.workloads = Err(UnreadableReason::QueryFailed);
    assert_eq!(serde_json::to_value(apps(&responses))?, failed);
    Ok(())
}

#[test]
#[trace("FR-190-AC-3")]
fn an_app_without_a_chart_label_does_not_state_its_version() -> Result<(), serde_json::Error> {
    let mut responses = observed();
    for workload in responses.workloads.iter_mut().flatten() {
        if let Some(labels) = workload.pointer_mut("/metadata/labels") {
            *labels = json!({});
        }
    }
    let report = serde_json::to_value(apps(&responses))?;
    let app = at(&report, "/value/0");
    assert_eq!(
        *at(app, "/version"),
        json!({"state": "not_stated", "reason": "not_reported"})
    );
    assert_eq!(*at(app, "/state"), json!({"state": "ready"}));
    Ok(())
}

#[test]
#[trace("FR-210-AC-6")]
fn the_state_of_an_app_follows_the_rollout_rules() -> Result<(), serde_json::Error> {
    let expired = json!({"observedGeneration": 1, "replicas": 1, "updatedReplicas": 1,
        "conditions": [{"type": "Progressing", "reason": "ProgressDeadlineExceeded"}]});
    let idle = json!({"observedGeneration": 1});
    let degraded = |reason: &str| json!({"state": "degraded", "reason": reason});
    for (responses, expected) in [
        (observed(), json!({"state": "ready"})),
        (deployed(1, &rolling(), None), degraded("workload_pending")),
        (
            deployed(1, &rolling(), Some("ImagePullBackOff")),
            degraded("workload_failed"),
        ),
        (deployed(1, &expired, None), degraded("workload_failed")),
        (deployed(0, &idle, None), degraded("scaled_to_zero")),
    ] {
        assert_eq!(state_of(&responses)?, expected);
    }
    // A failing pod of the former revision says nothing about the present one.
    let mut former = deployed(1, &rolling(), Some("ImagePullBackOff"));
    for pod in former.pods.iter_mut().flatten() {
        if let Some(hash) = pod.pointer_mut("/metadata/labels/pod-template-hash") {
            *hash = json!("old");
        }
    }
    assert_eq!(state_of(&former)?, degraded("workload_pending"));
    Ok(())
}

#[test]
#[trace("FR-210-AC-6")]
fn an_unproved_app_state_is_unknown() -> Result<(), serde_json::Error> {
    let unknown = json!({"state": "unknown", "reason": "unreadable"});
    let mut unreported = observed();
    for workload in unreported.workloads.iter_mut().flatten() {
        if let Some(workload) = workload.as_object_mut() {
            workload.remove("status");
        }
    }
    assert_eq!(state_of(&unreported)?, unknown);

    let mut without_pods = deployed(1, &rolling(), None);
    without_pods.pods = Err(UnreadableReason::QueryFailed);
    assert_eq!(state_of(&without_pods)?, unknown);

    let mut without_sets = deployed(1, &rolling(), None);
    without_sets.replica_sets = Err(UnreadableReason::QueryFailed);
    assert_eq!(state_of(&without_sets)?, unknown);

    // The controller alone proves a finished rollout.
    let mut proved = observed();
    proved.pods = Err(UnreadableReason::QueryFailed);
    proved.replica_sets = Err(UnreadableReason::QueryFailed);
    assert_eq!(state_of(&proved)?, json!({"state": "ready"}));
    Ok(())
}
