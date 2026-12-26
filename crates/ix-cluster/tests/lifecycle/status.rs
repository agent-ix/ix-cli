// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The proved state of a cluster and the report of its apps.

use ix_cluster::{Holder, LocalReport, NotReadReason, PodReason, UnreadableReason};

use super::*;

const WORKLOADS: &str = "deployments,statefulsets,daemonsets";
const SCHEMA: &str = include_str!("../../../../docs/schemas/local-report.schema.json");

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn list(items: &Value) -> Value {
    json!({ "items": items })
}

pub(super) fn node(name: &str, ready: bool) -> Value {
    json!({
        "metadata": {"name": name, "creationTimestamp": "2026-01-01T00:00:00Z"},
        "status": {"conditions": [
            {"type": "Ready", "status": if ready { "True" } else { "False" }},
        ]},
    })
}

/// A cluster with two ready nodes and one app, whose pod is ready.
pub(super) fn ready() -> Fixture {
    let fixture = Fixture::new();
    let labels = json!({"app": "turbine"});
    let spec = json!({
        "containers": [{"name": "api", "image": "turbine:1.2.3"}],
        "volumes": [{"persistentVolumeClaim": {"claimName": "data"}}],
    });
    let metadata = json!({"name": "turbine", "namespace": "farm", "labels": labels});
    fixture.state.borrow_mut().lists = BTreeMap::from([
        (
            "nodes",
            list(&json!([node(CONTROL, true), node(WORKER, true)])),
        ),
        (
            "pods",
            list(&json!([{
                "metadata": metadata, "spec": spec,
                "status": {
                    "phase": "Running", "conditions": [{"type": "Ready", "status": "True"}],
                    "containerStatuses": [{"name": "api", "restartCount": 0,
                        "imageID": "turbine@sha256:abc"}],
                },
            }])),
        ),
        (
            WORKLOADS,
            list(&json!([{
                "kind": "Deployment", "metadata": metadata,
                "spec": {"replicas": 1, "selector": {"matchLabels": labels},
                    "template": {"metadata": {"labels": labels}, "spec": spec}},
                "status": {"replicas": 1, "updatedReplicas": 1, "readyReplicas": 1,
                    "availableReplicas": 1},
            }])),
        ),
        ("replicasets", list(&json!([]))),
        (
            "persistentvolumeclaims",
            list(&json!([{
                "metadata": {"name": "data", "namespace": "farm"},
                "status": {"phase": "Bound", "capacity": {"storage": "1Gi"}},
            }])),
        ),
        (
            "services",
            list(&json!([{
                "metadata": metadata,
                "spec": {"selector": labels, "ports": [{"port": 80}]},
            }])),
        ),
        ("ingresses", list(&json!([]))),
    ]);
    fixture
}

/// Whether the provider saw a request to the Kubernetes API since the last call.
fn asked_kubernetes(fixture: &Fixture) -> bool {
    std::mem::take(&mut fixture.state.borrow_mut().calls)
        .iter()
        .any(|call| {
            ["Kubectl --context", "HTTPS", "Probe"]
                .iter()
                .any(|api| call.starts_with(api))
        })
}

/// Whether `value` conforms to `schema`. A keyword that this check does not know refuses it.
fn conforms(root: &Value, schema: &Value, value: &Value) -> bool {
    let Some(rules) = schema.as_object() else {
        return false;
    };
    let members = |name: &str| rules.get(name).and_then(Value::as_object);
    rules.iter().all(|(keyword, rule)| match keyword.as_str() {
        "$schema" | "$defs" | "title" => true,
        "$ref" => rule
            .as_str()
            .and_then(|path| root.pointer(path.strip_prefix('#')?))
            .is_some_and(|target| conforms(root, target, value)),
        "oneOf" => {
            let matching = rule
                .as_array()
                .into_iter()
                .flatten()
                .filter(|choice| conforms(root, choice, value));
            matching.count() == 1
        }
        "const" => rule == value,
        "enum" => rule
            .as_array()
            .is_some_and(|allowed| allowed.contains(value)),
        "type" => match rule.as_str() {
            Some("object") => value.is_object(),
            Some("array") => value.is_array(),
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("integer") => value.is_u64(),
            _ => false,
        },
        "format" => value
            .as_str()
            .is_some_and(|text| rule == "date-time" && text.ends_with('Z')),
        "minimum" => value.as_u64() >= rule.as_u64(),
        "maximum" => value.as_u64() <= rule.as_u64(),
        "required" => rule
            .as_array()
            .into_iter()
            .flatten()
            .all(|name| name.as_str().is_some_and(|name| value.get(name).is_some())),
        "additionalProperties" => {
            rule == false
                && value.as_object().is_some_and(|object| {
                    object.keys().all(|name| {
                        members("properties").is_some_and(|known| known.contains_key(name))
                    })
                })
        }
        "properties" => members("properties")
            .into_iter()
            .flatten()
            .all(|(name, rule)| {
                value
                    .get(name)
                    .is_none_or(|value| conforms(root, rule, value))
            }),
        "items" => value
            .as_array()
            .into_iter()
            .flatten()
            .all(|item| conforms(root, rule, item)),
        _ => false,
    })
}

#[test]
#[trace("FR-209-AC-1", "FR-071-AC-1")]
fn a_running_pod_that_is_not_ready_degrades_the_cluster() -> Outcome {
    let tmp = TempDir::new()?;
    let fixture = ready();
    let cluster = fixture.cluster(tmp.path())?;
    let status = cluster.status()?;
    assert_eq!(status.state, ClusterState::Ready);
    assert_eq!(status.reasons, [] as [ClusterReason; 0]);

    let pod = |name: &str, status: Value| json!({"metadata": {"name": name, "namespace": "farm"}, "status": status});
    let mut leaving = pod("leaving", json!({"phase": "Pending"}));
    leaving
        .pointer_mut("/metadata")
        .and_then(Value::as_object_mut)
        .ok_or("no metadata")?
        .insert("deletionTimestamp".into(), json!("2026-01-01T00:00:00Z"));
    fixture.state.borrow_mut().lists.insert(
        "pods",
        list(&json!([
            pod(
                "unready",
                json!({"phase": "Running", "conditions": [{"type": "Ready", "status": "False"}]})
            ),
            pod("silent", json!({"phase": "Running"})),
            pod("done", json!({"phase": "Succeeded"})),
            pod("failed", json!({"phase": "Failed"})),
            leaving,
        ])),
    );
    let status = cluster.status()?;
    assert_eq!(status.state, ClusterState::Degraded);
    assert_eq!(status.reasons, [ClusterReason::PodsUnhealthy {}]);
    assert!(status.complete());
    let Observed::Read { value } = status.unhealthy_pods else {
        return Err("the pods were not read".into());
    };
    assert_eq!(
        value
            .iter()
            .map(|pod| (pod.name.as_str(), pod.reason))
            .collect::<Vec<_>>(),
        [
            ("unready", PodReason::NotReady),
            ("silent", PodReason::Unreported),
            ("failed", PodReason::NotRunning),
            ("leaving", PodReason::Terminating),
        ]
    );
    Ok(())
}

#[test]
#[trace("FR-209-AC-2")]
fn an_absent_and_a_halted_cluster_are_complete_without_a_kubernetes_request() -> Outcome {
    for (present, state, reason) in [
        (false, ClusterState::Absent, NotReadReason::ClusterAbsent),
        (true, ClusterState::Halted, NotReadReason::ClusterHalted),
    ] {
        let tmp = TempDir::new()?;
        let fixture = ready();
        let cluster = fixture.cluster(tmp.path())?;
        {
            let mut provider = fixture.state.borrow_mut();
            provider.present = present;
            provider.powers = BTreeMap::from([(CONTROL, false), (WORKER, false)]);
        }
        asked_kubernetes(&fixture);
        let report = cluster.inventory()?;
        assert!(!asked_kubernetes(&fixture), "{state:?}");
        assert_eq!(report.cluster.state, state);
        assert_eq!(report.cluster.nodes, Observed::NotRead { reason });
        assert_eq!(report.cluster.unhealthy_pods, Observed::NotRead { reason });
        assert_eq!(report.apps, Observed::NotRead { reason });
        assert!(report.complete());
    }
    Ok(())
}

#[test]
#[trace("FR-209-AC-2")]
fn a_stopped_member_degrades_the_cluster_unless_it_serves_the_api() -> Outcome {
    let tmp = TempDir::new()?;
    let fixture = ready();
    let cluster = fixture.cluster(tmp.path())?;
    let stopped = |node: &str| ClusterReason::MemberStopped {
        node: node.to_owned(),
    };
    fixture.state.borrow_mut().powers.insert(WORKER, false);
    let status = cluster.status()?;
    assert_eq!(status.state, ClusterState::Degraded);
    assert_eq!(status.reasons, [stopped(WORKER)]);
    assert!(status.complete());

    fixture.state.borrow_mut().powers = BTreeMap::from([(CONTROL, false), (WORKER, true)]);
    let status = cluster.status()?;
    assert_eq!(status.state, ClusterState::Unknown);
    assert!(status.reasons.contains(&stopped(CONTROL)));
    assert!(
        status
            .reasons
            .iter()
            .any(|reason| matches!(reason, ClusterReason::ApiUnreadable { .. }))
    );
    assert!(!status.complete());
    Ok(())
}

#[test]
#[trace("FR-209-AC-3")]
fn each_failed_read_gives_an_unknown_state_with_its_code() -> Outcome {
    let tmp = TempDir::new()?;
    let members: [fn(&mut State); 3] = [
        |state| state.fail_list = true,
        |state| state.malformed_list = true,
        |state| state.owned = false,
    ];
    for (fault, code) in
        members
            .into_iter()
            .zip([ErrorCode::Provider, ErrorCode::Target, ErrorCode::Target])
    {
        let fixture = ready();
        let cluster = fixture.cluster(tmp.path())?;
        fault(&mut fixture.state.borrow_mut());
        let report = cluster.inventory()?;
        assert_eq!(report.cluster.state, ClusterState::Unknown);
        assert_eq!(
            report.cluster.reasons,
            [ClusterReason::MembershipUnreadable { code }]
        );
        assert!(report.cluster.nodes.failed() && report.apps.failed() && !report.complete());
    }
    for (resource, response, reason) in [
        ("nodes", Value::Null, UnreadableReason::QueryFailed),
        ("nodes", json!({}), UnreadableReason::Malformed),
        ("pods", Value::Null, UnreadableReason::QueryFailed),
        ("pods", json!({}), UnreadableReason::Malformed),
    ] {
        let fixture = ready();
        let cluster = fixture.cluster(tmp.path())?;
        fixture.state.borrow_mut().lists.insert(resource, response);
        let status = cluster.status()?;
        assert_eq!(status.state, ClusterState::Unknown);
        assert_eq!(
            status.reasons,
            [ClusterReason::ApiUnreadable {
                code: ErrorCode::Provider
            }]
        );
        let (nodes, pods) = (status.nodes, status.unhealthy_pods);
        if resource == "nodes" {
            assert_eq!(nodes, Observed::Unreadable { reason });
            assert_eq!(pods, Observed::Read { value: Vec::new() });
        } else {
            assert!(matches!(nodes, Observed::Read { value } if value.len() == 2));
            assert_eq!(pods, Observed::Unreadable { reason });
        }
    }
    Ok(())
}

#[test]
#[trace("FR-209-AC-3", "FR-190-AC-4")]
fn a_failed_app_read_marks_only_the_parts_that_need_it() -> Outcome {
    let tmp = TempDir::new()?;
    let app = "/apps/value/0";
    for (resource, parts) in [
        (
            "persistentvolumeclaims",
            vec!["/volumes/value/0/phase", "/volumes/value/0/capacity"],
        ),
        ("services", vec!["/addresses"]),
        ("ingresses", vec!["/addresses"]),
        ("pods", vec!["/volumes", "/images/0/digest"]),
    ] {
        let fixture = ready();
        let cluster = fixture.cluster(tmp.path())?;
        fixture
            .state
            .borrow_mut()
            .lists
            .insert(resource, Value::Null);
        let report = cluster.inventory()?;
        assert!(!report.complete(), "{resource}");
        let mut written = serde_json::to_value(&report)?;
        for part in parts {
            let part = written
                .pointer_mut(&format!("{app}{part}"))
                .ok_or("missing part")?;
            assert_eq!(
                part.take(),
                json!({"state": "unreadable", "reason": "query_failed"}),
                "{resource}"
            );
        }
        let rest = written.get("apps").ok_or("missing apps")?.to_string();
        assert!(!rest.contains("unreadable"), "{resource}: {rest}");
    }
    let fixture = ready();
    let cluster = fixture.cluster(tmp.path())?;
    fixture
        .state
        .borrow_mut()
        .lists
        .insert(WORKLOADS, Value::Null);
    let report = cluster.inventory()?;
    assert_eq!(report.cluster.state, ClusterState::Ready);
    assert_eq!(
        report.apps,
        Observed::Unreadable {
            reason: UnreadableReason::QueryFailed
        }
    );
    assert!(!report.complete());
    Ok(())
}

#[test]
#[trace("FR-209-AC-4")]
fn status_reports_the_lease_holder_without_waiting() -> Outcome {
    let tmp = TempDir::new()?;
    let fixture = ready();
    let cluster = fixture.cluster(tmp.path())?;
    assert_eq!(cluster.status()?.holder, Holder::Idle);
    let lease = fixture.cluster(tmp.path())?.lease()?;
    let before = fixture.paused.get();
    let status = cluster.status()?;
    assert_eq!(status.holder, Holder::Held);
    assert_eq!(status.state, ClusterState::Ready);
    assert_eq!(fixture.paused.get(), before);
    assert_eq!(
        cluster.lease().err().map(|error| error.code()),
        Some(ErrorCode::Busy)
    );
    drop(lease);
    assert_eq!(cluster.status()?.holder, Holder::Idle);
    Ok(())
}

#[test]
#[trace("FR-209-AC-4")]
fn a_mutation_waits_for_a_status_check_to_end() -> Outcome {
    let tmp = TempDir::new()?;
    let fixture = ready();
    let cluster = fixture.cluster(tmp.path())?;
    drop(cluster.lease()?);
    let lock = fs::read_dir(tmp.path())?.next().ok_or("no lock file")??;
    let check = File::open(lock.path())?;
    check.try_lock_shared()?;
    fixture.checking.set(Some(check));
    // Two checks do not report each other as a holder.
    assert_eq!(cluster.status()?.holder, Holder::Idle);
    let lease = cluster.lease()?;
    assert_eq!(cluster.status()?.holder, Holder::Held);
    drop(lease);
    Ok(())
}

#[test]
#[trace("FR-190-AC-1", "FR-190-AC-5", "FR-209-AC-5")]
fn each_report_conforms_to_the_published_schema_and_refuses_an_unknown_member() -> Outcome {
    let tmp = TempDir::new()?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    let faults: [fn(&mut State); 5] = [
        |_| {},
        |state| state.present = false,
        |state| state.powers = BTreeMap::from([(CONTROL, false), (WORKER, false)]),
        |state| state.fail_list = true,
        |state| {
            state.powers.insert(WORKER, false);
            state.lists.remove("pods");
        },
    ];
    let mut reports = vec![LocalReport::unverified(TARGET, ErrorCode::Timeout)];
    for fault in faults {
        let fixture = ready();
        let cluster = fixture.cluster(tmp.path())?;
        fault(&mut fixture.state.borrow_mut());
        reports.push(cluster.inventory()?);
        let state = fixture.state.borrow();
        assert!(
            !state
                .calls
                .iter()
                .any(|call| call.contains("secret") || call.contains("configmap"))
        );
        assert_eq!(state.writes, [] as [String; 0]);
    }
    let mut extended = 0;
    for report in reports {
        let written = serde_json::to_value(&report)?;
        assert!(conforms(&schema, &schema, &written), "{written}");
        assert_eq!(
            serde_json::from_value::<LocalReport>(written.clone())?,
            report
        );
        for path in [
            "",
            "/cluster",
            "/cluster/nodes",
            "/cluster/nodes/value/0",
            "/cluster/reasons/0",
            "/cluster/unhealthy_pods/value/0",
            "/apps",
            "/apps/value/0",
            "/apps/value/0/state",
            "/apps/value/0/version",
        ] {
            let mut unknown = written.clone();
            let Some(object) = unknown.pointer_mut(path).and_then(Value::as_object_mut) else {
                continue;
            };
            object.insert("extra".into(), json!(1));
            extended += 1;
            assert!(!conforms(&schema, &schema, &unknown), "{path}");
            assert!(
                serde_json::from_value::<LocalReport>(unknown).is_err(),
                "{path}"
            );
        }
    }
    assert!(extended > 20, "{extended}");
    Ok(())
}
