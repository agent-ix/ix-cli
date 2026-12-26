// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! A restart may patch only the exact owned workload observed as needing it.

use super::*;

#[test]
#[trace("FR-110-AC-5")]
fn a_replacement_after_restart_observation_is_not_patched() -> Test {
    const MAKEFILE: &str = "build:\n\ttrue\nkind-load:\n\tkind load docker-image demo:dev --name $(IX_KIND_CLUSTER_NAME)\n";

    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("workload", &workload("demo", "demo:dev"))])?;
    write(&fixture.root.path().join("dev/demo/Makefile"), MAKEFILE)?;
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);

    let old_uid = fixture
        .api
        .state()
        .get(DEPLOYMENT)
        .and_then(|object| object.pointer("/metadata/uid"))
        .and_then(Value::as_str)
        .ok_or("installed workload has no UID")?
        .to_owned();
    fixture.api.take_writes();
    *fixture
        .host
        .build
        .lock()
        .map_err(|_| "poisoned image state")? = '2';
    let target = DEPLOYMENT.to_owned();
    let mut reads = 0;
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if line == format!("GET {target}") {
            reads += 1;
            if reads == 5 {
                let _ = state.remove(&target);
                state.insert(
                    &target,
                    json!({
                        "apiVersion": "apps/v1",
                        "kind": "Deployment",
                        "metadata": {
                            "name": "demo",
                            "labels": {"app.kubernetes.io/managed-by": "Helm"},
                            "annotations": {
                                "meta.helm.sh/release-name": "demo",
                                "meta.helm.sh/release-namespace": "apps"
                            }
                        },
                        "spec": {
                            "selector": {"matchLabels": {"app": "demo"}},
                            "template": {
                                "metadata": {"labels": {"app": "demo"}},
                                "spec": {"containers": [
                                    {"name": "main", "image": "replacement:foreign"}
                                ]}
                            }
                        }
                    }),
                );
            }
        }
    }));

    let _ = fixture.apply(&["demo"])?;
    fixture.api.state().interference = None;
    let replacement = fixture
        .api
        .state()
        .get(DEPLOYMENT)
        .ok_or("replacement workload disappeared")?;
    let new_uid = replacement
        .pointer("/metadata/uid")
        .and_then(Value::as_str)
        .ok_or("replacement workload has no UID")?;
    assert_ne!(new_uid, old_uid);
    assert_eq!(
        replacement.pointer("/spec/template/spec/containers/0/image"),
        Some(&json!("replacement:foreign"))
    );
    assert!(
        fixture
            .api
            .take_writes()
            .iter()
            .all(|write| !write.starts_with(&format!("PATCH {DEPLOYMENT}")))
    );
    Ok(())
}
