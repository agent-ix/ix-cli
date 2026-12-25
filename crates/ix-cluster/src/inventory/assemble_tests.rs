// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::*;
use crate::{ClusterState, LocalReport};

fn items(items: Value) -> Response {
    Ok(json!({ "items": items }).to_string().into_bytes())
}

fn observed() -> Responses {
    let labels = json!({"app.kubernetes.io/instance": "turbine"});
    let spec = json!({
        "containers": [{"name": "api", "image": "ghcr.io/agent-ix/turbine:1.2.3",
            "env": [{"name": "PASSWORD", "value": "hidden-value"}]}],
        "volumes": [{"persistentVolumeClaim": {"claimName": "data"}}]
    });
    Responses {
        workloads: items(json!([{
            "kind": "Deployment",
            "metadata": {"name": "turbine-api", "namespace": "farm", "generation": 1,
                "annotations": {"meta.helm.sh/release-name": "turbine"},
                "labels": {"helm.sh/chart": "turbine-1.2.3"}},
            "spec": {"replicas": 1, "selector": {"matchLabels": labels},
                "template": {"metadata": {"labels": labels}, "spec": spec}},
            "status": {"observedGeneration": 1, "readyReplicas": 1}
        }])),
        pods: items(json!([{
            "metadata": {"name": "turbine-api-1", "namespace": "farm", "labels": labels},
            "spec": spec,
            "status": {"containerStatuses": [{"name": "api",
                "imageID": "ghcr.io/agent-ix/turbine@sha256:abc"}]}
        }])),
        claims: items(json!([{
            "metadata": {"name": "data", "namespace": "farm"},
            "status": {"phase": "Bound", "capacity": {"storage": "1Gi"}}
        }])),
        services: items(json!([{
            "metadata": {"name": "turbine", "namespace": "farm"},
            "spec": {"selector": labels, "ports": [{"port": 80}]}
        }])),
        ingresses: items(json!([{
            "metadata": {"name": "turbine", "namespace": "farm"},
            "spec": {"rules": [{"host": "turbine.ix.test", "http": {"paths": [
                {"backend": {"service": {"name": "turbine"}}}]}}]}
        }])),
    }
}

#[test]
#[trace("FR-190-AC-2", "FR-190-AC-5")]
fn an_observed_app_reports_every_part_and_no_values() -> Result<(), serde_json::Error> {
    let report = serde_json::to_value(apps(&observed()))?;
    assert_eq!(
        report["value"][0],
        json!({
            "name": "turbine", "namespace": "farm",
            "version": {"state": "read", "value": "1.2.3"},
            "images": [{"reference": "ghcr.io/agent-ix/turbine:1.2.3",
                "digest": {"state": "read", "value": "sha256:abc"}}],
            "health": "healthy",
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
#[trace("FR-190-AC-4")]
fn a_failed_read_marks_its_parts_unreadable() -> Result<(), serde_json::Error> {
    let mut responses = observed();
    responses.pods = Err(UnreadableReason::QueryFailed);
    responses.services = Ok(b"not json".to_vec());
    let app = serde_json::to_value(apps(&responses))?["value"][0].clone();
    let failed = json!({"state": "unreadable", "reason": "query_failed"});
    assert_eq!(app["volumes"], failed);
    assert_eq!(app["images"][0]["digest"], failed);
    assert_eq!(
        app["addresses"],
        json!({"state": "unreadable", "reason": "malformed"})
    );

    responses.workloads = Err(UnreadableReason::QueryFailed);
    assert_eq!(serde_json::to_value(apps(&responses))?, failed);
    Ok(())
}

#[test]
#[trace("FR-190-AC-1", "FR-190-AC-3")]
fn an_unobserved_cluster_is_unreadable_in_the_published_shape() -> Result<(), serde_json::Error> {
    let report = LocalReport::unobserved("ix", ClusterState::Absent);
    assert!(!report.complete());
    let written = serde_json::to_value(&report)?;
    assert_eq!(
        written["apps"],
        json!({"state": "unreadable", "reason": "cluster_absent"})
    );
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../docs/schemas/local-report.schema.json"
    ))?;
    let required: Vec<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(required.len(), 3);
    assert!(required.iter().all(|key| written.get(key).is_some()));
    Ok(())
}
