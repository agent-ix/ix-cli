// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Release states of an apply and a halt (FR-210).

use super::inputs::two_namespaces;
use super::*;

const SECRETS: &str = "/api/v1/namespaces/other/secrets";
const CONTRACT: &str = "secrets:\n  - name: login\n    keys:\n      - secretKey: password\n        env: DEMO_PASSWORD\n";

const fn degraded(reason: ReleaseDegraded) -> ReleaseState {
    ReleaseState::Degraded { reason }
}

/// Number of dispatched Helm upgrades.
fn upgrades(fixture: &Fixture) -> usize {
    fixture
        .calls("Helm")
        .iter()
        .filter(|call| call.contains(" upgrade "))
        .count()
}

/// Mark the first revision of `demo` with another Helm status.
fn restate(fixture: &Fixture, status: &str) -> Test {
    let path = format!("{REVISION}.v1");
    let mut state = fixture.api.state();
    let secret = with_state(state.get(&path).ok_or("no revision")?, status)?;
    state.update(&path, |stored| *stored = secret);
    Ok(())
}

#[test]
#[trace("FR-210-AC-1")]
fn each_condition_of_a_release_has_its_own_state() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("workload", &workload("demo", "demo:1"))])?;
    assert_eq!(fixture.states(&["demo"])?, [ReleaseState::Absent {}]);
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(
        reports
            .iter()
            .map(|report| report.state)
            .collect::<Vec<_>>(),
        [ReleaseState::Ready {}]
    );
    assert_eq!(fixture.states(&["demo"])?, [ReleaseState::Ready {}]);

    let ready = fixture.api.state().get(DEPLOYMENT).cloned();
    let ready = ready.ok_or("no workload")?;
    let pending = json!({"observedGeneration": 1, "replicas": 1});
    let mut failed = pending.clone();
    failed["conditions"] = json!([{"type": "Progressing", "status": "False",
        "reason": "ProgressDeadlineExceeded"}]);
    for (replicas, status, expected) in [
        (1, pending, ReleaseDegraded::WorkloadPending),
        (1, failed, ReleaseDegraded::WorkloadFailed),
        (
            0,
            json!({"observedGeneration": 1}),
            ReleaseDegraded::ScaledToZero,
        ),
    ] {
        fixture.api.state().update(DEPLOYMENT, |object| {
            object["spec"]["replicas"] = json!(replicas);
            object["status"] = status;
        });
        assert_eq!(fixture.states(&["demo"])?, [degraded(expected)]);
    }
    fixture.api.state().remove(DEPLOYMENT);
    assert_eq!(
        fixture.states(&["demo"])?,
        [degraded(ReleaseDegraded::WorkloadFailed)]
    );
    fixture.api.state().insert(DEPLOYMENT, ready);

    fixture.chart("demo", &[("workload", &workload("demo", "demo:2"))])?;
    assert_eq!(
        fixture.states(&["demo"])?,
        [degraded(ReleaseDegraded::IntentDiffers)]
    );
    // The failed command decides before the intent does.
    restate(&fixture, "failed")?;
    assert_eq!(
        fixture.states(&["demo"])?,
        [degraded(ReleaseDegraded::HelmFailed)]
    );
    Ok(())
}

#[test]
#[trace("FR-210-AC-1")]
fn a_changed_credential_is_written_without_an_upgrade() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    write(
        &fixture.root.path().join("dev/demo/ix-local.secrets.yaml"),
        CONTRACT,
    )?;
    for value in ["first", "second"] {
        fixture
            .sources
            .environment
            .insert("DEMO_PASSWORD".to_owned(), value.to_owned());
        let reports = fixture.apply(&["demo"])?;
        assert_eq!(outcomes(&reports), [Outcome::Converged]);
        let report = reports.first().ok_or("no report")?;
        assert_eq!(report.state, ReleaseState::Ready {});
        assert_eq!(report.revision, Some(1));
    }
    Ok(())
}

#[test]
#[trace("FR-210-AC-2")]
fn an_unknown_state_stops_the_plan_before_a_credential_lookup() -> Test {
    for (reason, code, outcome) in [
        (
            ReleaseUnknown::OperationPending,
            DeployErrorCode::Indeterminate,
            Outcome::Indeterminate,
        ),
        (
            ReleaseUnknown::ForeignOwner,
            DeployErrorCode::Conflict,
            Outcome::Failed,
        ),
        (
            ReleaseUnknown::Unreadable,
            DeployErrorCode::Indeterminate,
            Outcome::Indeterminate,
        ),
    ] {
        let mut fixture = Fixture::new(None)?;
        two_namespaces(&fixture)?;
        assert_eq!(
            outcomes(&fixture.apply(&["demo", "other"])?),
            [Outcome::Converged; 2]
        );
        write(
            &fixture.root.path().join("dev/demo/ix-local.secrets.yaml"),
            CONTRACT,
        )?;
        let (expected, message) = match reason {
            ReleaseUnknown::OperationPending => {
                let path = format!("{SECRETS}/sh.helm.release.v1.other.v1");
                let mut state = fixture.api.state();
                let secret = with_state(state.get(&path).ok_or("no revision")?, "pending-install")?;
                state.update(&path, |stored| *stored = secret);
                (
                    "operation_pending",
                    "Run ix local halt other --namespace other",
                )
            }
            ReleaseUnknown::ForeignOwner => {
                let chart = fixture.root.path().join("dev/other/helm/Chart.yaml");
                write(
                    &chart,
                    CHART
                        .replace("name: demo", "name: foreign")
                        .replace("apps", "other"),
                )?;
                ("foreign_owner", "belongs to another chart")
            }
            ReleaseUnknown::Unreadable => {
                fixture.api.state().unreadable.insert(SECRETS.to_owned());
                ("unreadable", "cannot be read")
            }
        };
        fixture.api.take_writes();
        fixture.sources.lookups.clear();
        let before = upgrades(&fixture);
        let reports = fixture.apply(&["demo", "other"])?;
        assert_eq!(outcomes(&reports), [Outcome::Unstarted, outcome]);
        let [sibling, unknown] = &*reports else {
            return Err("not two reports".into());
        };
        assert_eq!(unknown.state, ReleaseState::Unknown { reason });
        assert_eq!(reason.as_str(), expected);
        assert_eq!(unknown.diagnostic, Some(code.as_str()));
        assert!(unknown.to_string().contains(message), "{unknown}");
        assert_eq!(unknown.stage, Stage::Preflight);
        assert!(
            matches!(
                sibling.state,
                ReleaseState::Ready {} | ReleaseState::Degraded { .. }
            ),
            "{sibling:?}"
        );
        assert_eq!(fixture.sources.lookups, [] as [String; 0]);
        assert_eq!(upgrades(&fixture), before);
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-210-AC-3")]
fn a_failed_halt_reports_the_state_that_remains() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    fixture.apply(&["demo"])?;
    // Another writer replaces an owned object just before its deletion.
    let target = format!("{APPS}/configmaps/settings");
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if line == format!("DELETE {target}")
            && let Some(object) = state.remove(&target)
        {
            state.insert(&target, object);
        }
    }));
    let report = fixture.halt(&[("demo", "apps")], false)?;
    fixture.api.state().interference = None;
    let row = report.releases.first().ok_or("no row")?;
    assert_eq!(row.outcome, HaltOutcome::Failed);
    assert!(
        !matches!(row.state, ReleaseState::Halted {} | ReleaseState::Absent {}),
        "{row:?}"
    );

    fixture
        .api
        .state()
        .unreadable
        .insert("/api/v1/namespaces/apps/secrets".to_owned());
    let report = fixture.halt(&[("demo", "apps")], false)?;
    assert_eq!(
        report.releases.first().map(|row| row.state),
        Some(ReleaseState::Unknown {
            reason: ReleaseUnknown::Unreadable
        })
    );
    Ok(())
}
