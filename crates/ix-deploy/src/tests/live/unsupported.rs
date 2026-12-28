// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Live operations on a platform that cannot keep the temporary kubeconfig private.

use super::*;

/// Requests and provider commands since the session started.
pub(super) fn effects(api: &Api, host: &Host) -> (Vec<String>, usize) {
    let commands = host
        .calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .len();
    (api.take_requests(), commands)
}

/// A cluster with one Helm revision and one object that a halt would remove.
fn installed() -> Result<Fixture, Box<dyn std::error::Error>> {
    let fixture = Fixture::new(None)?;
    fixture.api.state().insert(
        &format!("{REVISION}.v1"),
        json!({"apiVersion": "v1", "kind": "Secret",
               "metadata": {"labels": {"owner": "helm", "name": "demo"}}}),
    );
    fixture.api.state().insert(
        &format!("{APPS}/configmaps/settings"),
        json!({"apiVersion": "v1", "kind": "ConfigMap",
               "metadata": {"labels": {"app.kubernetes.io/managed-by": "Helm"}}}),
    );
    Ok(fixture)
}

#[test]
#[trace("FR-160-AC-10")]
fn apply_refuses_every_release_before_a_request_or_command() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    let (root, api) = (fixture.root.path().to_owned(), fixture.api.clone());
    let (reports, before, after) = fixture.session(|session, host, cluster| {
        session.without_private_kubeconfig();
        let plan = planned_for(cluster, &root, &["demo"], |_| {})?;
        let plan = Helm::new(host).prepare_apply(&api, plan)?;
        let (_, before) = effects(&api, host);
        let reports = plan.apply(session, true)?;
        Ok((reports, before, effects(&api, host)))
    })?;
    assert_eq!(after, (Vec::new(), before));
    let [report] = reports.as_slice() else {
        return Err("expected one report".into());
    };
    assert_eq!(report.outcome, Outcome::Failed);
    assert_eq!(report.diagnostic, Some("deploy_unavailable"));
    assert!(!report.helm_started);
    assert!(
        report
            .to_string()
            .contains("private temporary configuration")
    );
    assert!(matches!(
        fixture.events.0.as_slice(),
        [
            DeployEvent::ReleaseFinished(key, Outcome::Failed),
            DeployEvent::Finished(DeployCompletion::Apply(Ok(_)))
        ] if *key == report.key
    ));
    assert_eq!(fixture.sources.lookups, [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-160-AC-10")]
fn halt_refuses_before_a_request_or_command() -> Test {
    let mut fixture = installed()?;
    let releases = targets(&[("demo", "apps")])?;
    let api = fixture.api.clone();
    let (code, before, after) = fixture.session(|session, host, _| {
        session.without_private_kubeconfig();
        let (_, before) = effects(&api, host);
        let code = session
            .halt(&releases, true)
            .err()
            .map(|error| error.code());
        Ok((code, before, effects(&api, host)))
    })?;
    assert_eq!(code, Some(DeployErrorCode::Unavailable));
    assert_eq!(after, (Vec::new(), before));
    assert!(matches!(
        fixture.events.0.as_slice(),
        [DeployEvent::Finished(DeployCompletion::Halt(Err(
            DeployErrorCode::Unavailable
        )))]
    ));
    Ok(())
}

#[test]
#[trace("FR-160-AC-10")]
fn release_removal_refuses_before_a_request_or_command() -> Test {
    let mut fixture = installed()?;
    let releases = targets(&[("demo", "apps")])?;
    let key = &releases.first().ok_or("missing release")?.key;
    let api = fixture.api.clone();
    let (code, before, after) = fixture.session(|session, host, _| {
        session.without_private_kubeconfig();
        let (_, before) = effects(&api, host);
        let code = session.remove_release(key).err().map(|error| error.code());
        Ok((code, before, effects(&api, host)))
    })?;
    assert_eq!(code, Some(DeployErrorCode::Unavailable));
    assert_eq!(after, (Vec::new(), before));
    assert!(matches!(
        fixture.events.0.as_slice(),
        [DeployEvent::Finished(DeployCompletion::Remove(Err(
            DeployErrorCode::Unavailable
        )))]
    ));
    Ok(())
}
