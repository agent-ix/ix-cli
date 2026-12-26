// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Remaining objects, foreign releases, claims and interruptions of a halt.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;

use super::inputs::two_namespaces;
use super::*;

const FORMER: &str = "/api/v1/namespaces/apps/configmaps/old";
const CLAIM: &str = "/api/v1/namespaces/apps/persistentvolumeclaims/data";
const CLAIM_CHART: &str = "apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: data\nspec:\n  accessModes: [ReadWriteOnce]\n";

fn claim() -> Value {
    json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": {"name": "data"}})
}

/// Fail an upgrade that no longer renders the object `old`.
fn fail_an_upgrade(fixture: &mut Fixture, old: &str) -> Test {
    fixture.chart("demo", &[("config", CONFIG), ("old", old)])?;
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    fixture.chart("demo", &[("config", &CONFIG.replace("first", "second"))])?;
    let target = format!("{APPS}/configmaps/settings");
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if line == format!("PATCH {target}")
            && let Some(object) = state.remove(&target)
        {
            state.insert(&target, object);
        }
    }));
    let reports = fixture.apply(&["demo"])?;
    fixture.api.state().interference = None;
    assert_eq!(outcomes(&reports), [Outcome::Failed]);
    assert!(fixture.api.state().get(FORMER).is_some());
    Ok(())
}

fn kept(report: &HaltReport) -> Vec<&str> {
    report
        .releases
        .iter()
        .flat_map(|row| row.kept.iter().map(ObjectKey::name))
        .collect()
}

pub(super) fn removes_objects_of_the_former_revision(helm: Option<&Path>) -> Test {
    let mut fixture = Fixture::new(helm)?;
    fail_an_upgrade(&mut fixture, OLD)?;
    // A replacement just before the deletion stops the halt and keeps the revisions.
    fixture.api.state().interference = Some(Box::new(|line, state| {
        if line == format!("DELETE {FORMER}")
            && let Some(object) = state.remove(FORMER)
        {
            state.insert(FORMER, object);
        }
    }));
    let report = fixture.halt(&[("demo", "apps")], false)?;
    fixture.api.state().interference = None;
    assert!(!report.succeeded(), "{report:?}");
    assert!(fixture.api.state().get(&format!("{REVISION}.v2")).is_some());

    let report = fixture.halt(&[("demo", "apps")], false)?;
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(kept(&report), [] as [&str; 0]);
    let state = fixture.api.state();
    assert_eq!(state.paths(), ["/api/v1/namespaces/apps"]);
    assert_eq!(state.unguarded, [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-161-AC-3")]
fn an_object_that_a_failed_upgrade_left_is_removed() -> Test {
    removes_objects_of_the_former_revision(None)
}

#[test]
#[trace("FR-161-AC-3")]
fn a_former_object_of_another_owner_and_a_retained_object_survive() -> Test {
    const RETAINED: &str = "  annotations:\n    helm.sh/resource-policy: keep\n";
    let retained = |text: &str| text.replace("name: old\n", &format!("name: old\n{RETAINED}"));
    let mut fixture = Fixture::new(None)?;
    fail_an_upgrade(&mut fixture, &retained(OLD))?;
    let report = fixture.halt(&[("demo", "apps")], false)?;
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(kept(&report), ["old"]);
    assert!(fixture.api.state().get(FORMER).is_some());

    let mut fixture = Fixture::new(None)?;
    fail_an_upgrade(&mut fixture, OLD)?;
    fixture.api.state().update(FORMER, |object| {
        object["metadata"]["annotations"] = json!({});
    });
    let report = fixture.halt(&[("demo", "apps")], false)?;
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(kept(&report), ["old"]);
    assert!(fixture.api.state().get(FORMER).is_some());

    // The last revision itself renders a retained object.
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("old", &retained(OLD))])?;
    fixture.apply(&["demo"])?;
    let report = fixture.halt(&[("demo", "apps")], false)?;
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(kept(&report), ["old"]);
    assert!(fixture.api.state().get(FORMER).is_some());
    Ok(())
}

#[test]
#[trace("FR-161-AC-8")]
fn a_release_of_another_chart_survives_with_the_claims_of_its_namespace() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    fixture.apply(&["demo"])?;
    fixture.api.state().insert(CLAIM, claim());
    fixture.api.take_writes();
    let mut foreign = targets(&[("demo", "apps")])?;
    for target in &mut foreign {
        target.chart = "other".to_owned();
    }
    let report = fixture.session(|session, _, _| session.halt(&foreign, true))?;
    let row = report.releases.first().ok_or("no row")?;
    assert_eq!(row.outcome, HaltOutcome::Failed);
    assert_eq!(
        row.state,
        ReleaseState::Unknown {
            reason: ReleaseUnknown::ForeignOwner
        }
    );
    assert!(
        row.message
            .as_deref()
            .is_some_and(|message| message.contains("belongs to another chart")),
        "{report:?}"
    );
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    assert!(fixture.api.state().get(CLAIM).is_some());
    Ok(())
}

#[test]
#[trace("FR-161-AC-5")]
fn a_replaced_claim_is_reported_as_deleted_and_not_as_kept() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG), ("claim", CLAIM_CHART)])?;
    fixture.apply(&["demo"])?;
    {
        let mut state = fixture.api.state();
        state.remove(CLAIM);
        state.insert(CLAIM, claim());
        // The controller binds the claim while the halt deletes it.
        let mut updated = false;
        state.interference = Some(Box::new(move |line, state| {
            if !updated && line == format!("DELETE {CLAIM}") {
                updated = true;
                state.update(CLAIM, |claim| claim["status"] = json!({"phase": "Bound"}));
            }
        }));
    }
    let report = fixture.halt(&[("demo", "apps")], true)?;
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(kept(&report), [] as [&str; 0]);
    assert_eq!(
        report
            .claims
            .iter()
            .map(ObjectKey::name)
            .collect::<Vec<_>>(),
        ["data"]
    );
    assert!(fixture.api.state().get(CLAIM).is_none());
    Ok(())
}

#[test]
#[trace("FR-161-AC-9")]
fn an_interruption_after_a_removed_release_keeps_its_claims() -> Test {
    let mut fixture = Fixture::new(None)?;
    two_namespaces(&fixture)?;
    fixture.apply(&["demo", "other"])?;
    fixture.api.state().insert(CLAIM, claim());
    let releases = targets(&[("demo", "apps"), ("other", "other")])?;
    let reached = Arc::new(AtomicBool::new(false));
    let resume = Arc::new(AtomicBool::new(false));
    let (signal, wait) = (Arc::clone(&reached), Arc::clone(&resume));
    fixture.api.state().interference = Some(Box::new(move |line, _| {
        // Hold the first request of the second release until the interrupt arrived.
        if line == "GET /api/v1/namespaces/other/secrets" && !signal.swap(true, Ordering::SeqCst) {
            while !wait.load(Ordering::SeqCst) {
                thread::yield_now();
            }
        }
    }));
    let report = fixture.session(|session, host, _| {
        thread::scope(|scope| {
            scope.spawn(|| {
                while !reached.load(Ordering::SeqCst) {
                    thread::yield_now();
                }
                host.cancelled.store(true, Ordering::Relaxed);
                resume.store(true, Ordering::SeqCst);
            });
            session.halt(&releases, true)
        })
    })?;
    fixture.api.state().interference = None;
    assert_eq!(
        report
            .releases
            .iter()
            .map(|row| row.outcome)
            .collect::<Vec<_>>(),
        [HaltOutcome::Removed, HaltOutcome::Failed]
    );
    assert!(report.cleanup.is_some());
    assert!(!report.succeeded());
    assert_eq!(report.claims.len(), 0);
    assert!(fixture.api.state().get(CLAIM).is_some());
    Ok(())
}
