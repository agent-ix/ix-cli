// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Refusals before dispatch do not leave namespace or credential writes behind.

use ix_trace_rs::trace;
use serde_json::json;

use super::*;

#[test]
#[trace("FR-109-AC-2", "FR-112-AC-1", "FR-113-AC-1")]
fn a_stale_release_revision_refuses_before_namespace_or_secret_writes() -> Test {
    const NAMESPACE: &str = "/api/v1/namespaces/apps";
    const SECRET: &str = "/api/v1/namespaces/apps/secrets/demo";
    const CONTRACT: &str = "secrets:\n  - name: demo\n    keys:\n      - secretKey: password\n        env: DEMO_PASSWORD\n";

    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    fixture.api.take_writes();
    fixture.api.state().remove(NAMESPACE);
    fixture.chart("demo", &[("config", CONFIG)])?;
    write(
        &fixture.root.path().join("dev/demo/ix-local.secrets.yaml"),
        CONTRACT,
    )?;
    fixture
        .sources
        .environment
        .insert("DEMO_PASSWORD".to_owned(), "synthetic-secret".to_owned());

    let root = fixture.root.path().to_owned();
    let api = fixture.api.clone();
    let result = fixture.session(|session, host, cluster| {
        let plan = planned_for(cluster, &root, &["demo"], |_| {})?;
        let plan = Helm::new(host).prepare_apply(&api, plan)?;
        let release = plan
            .releases()
            .first()
            .ok_or_else(|| DeployError::new(DeployErrorCode::Invalid, "missing release"))?;
        let command = crate::helm::upgrade(release, "example")?;
        session.dispatch(
            release,
            Change::Install,
            ReleaseObservation::Absent,
            &command,
        )
    });

    assert!(result.is_err());
    assert!(fixture.api.state().get(NAMESPACE).is_none());
    assert!(fixture.api.state().get(SECRET).is_none());
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-112-AC-1")]
fn an_unadmitted_rendered_object_refuses_before_namespace_writes() -> Test {
    const NAMESPACE: &str = "/api/v1/namespaces/apps";
    const CONFIG_MAP: &str = "/api/v1/namespaces/apps/configmaps/settings";

    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    fixture.api.state().insert(
        CONFIG_MAP,
        json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "settings"},
            "data": {"mode": "foreign"}
        }),
    );
    fixture.api.take_writes();

    let root = fixture.root.path().to_owned();
    let api = fixture.api.clone();
    let result = fixture.session(|session, host, cluster| {
        let plan = planned_for(cluster, &root, &["demo"], |_| {})?;
        let plan = Helm::new(host).prepare_apply(&api, plan)?;
        let release = plan
            .releases()
            .first()
            .ok_or_else(|| DeployError::new(DeployErrorCode::Invalid, "missing release"))?;
        let command = crate::helm::upgrade(release, "example")?;
        session.dispatch(
            release,
            Change::Install,
            ReleaseObservation::Absent,
            &command,
        )
    });

    assert!(result.is_err());
    assert!(fixture.api.state().get(NAMESPACE).is_none());
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}
