// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use super::*;

#[test]
#[trace("FR-207-AC-1", "FR-207-AC-5")]
fn apply_and_halt_finish_with_the_report_used_by_the_caller() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("workload", &workload("demo", "demo:1"))])?;
    let apply = fixture.apply(&["demo"])?;
    let transitions = |events: &[DeployEvent]| {
        events
            .iter()
            .filter_map(|event| match event {
                DeployEvent::State(change) => Some((change.from, change.to)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        transitions(&fixture.events.0),
        [
            (
                Some(DeployState::Observed(ReleaseState::Absent {})),
                Some(DeployState::Creating)
            ),
            (
                Some(DeployState::Creating),
                Some(DeployState::Observed(ReleaseState::Ready {}))
            ),
        ]
    );
    let last = fixture.events.0.last();
    if let Some(DeployEvent::Finished(DeployCompletion::Apply(Ok(report)))) = last {
        assert_eq!(serde_json::to_value(report)?, serde_json::to_value(&apply)?);
    } else {
        return Err(io::Error::other(format!("unexpected final event: {last:?}")).into());
    }

    fixture.events.0.clear();
    let halt = fixture.halt(&[("demo", "apps")], false)?;
    assert_eq!(
        transitions(&fixture.events.0),
        [
            (None, Some(DeployState::Halting)),
            (
                Some(DeployState::Halting),
                Some(DeployState::Observed(ReleaseState::Halted {}))
            ),
        ]
    );
    let last = fixture.events.0.last();
    if let Some(DeployEvent::Finished(DeployCompletion::Halt(Ok(report)))) = last {
        assert_eq!(serde_json::to_value(report)?, serde_json::to_value(&halt)?);
    } else {
        return Err(io::Error::other(format!("unexpected final event: {last:?}")).into());
    }
    Ok(())
}

#[test]
#[trace("FR-207-AC-2")]
fn a_refused_deployment_finishes_without_claiming_a_helm_transition() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    fixture.api.state().insert(
        "/api/v1/namespaces/apps/configmaps/settings",
        json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "settings"}}),
    );
    let refusal = fixture.apply(&["demo"]);
    assert!(refusal.is_err());
    assert!(matches!(
        fixture.events.0.as_slice(),
        [DeployEvent::Finished(DeployCompletion::Apply(Err(_)))]
    ));
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-207-AC-2")]
fn a_dispatched_helm_failure_keeps_the_transition_and_reports_the_observed_state() -> Test {
    const PATH: &str = "/api/v1/namespaces/apps/configmaps/settings";
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    fixture.api.state().interference = Some(Box::new(|line, state| {
        if line.starts_with("POST ") && line.ends_with("/configmaps") && state.get(PATH).is_none() {
            state.insert(
                PATH,
                json!({"apiVersion": "v1", "kind": "ConfigMap",
                "metadata": {"name": "settings"}, "data": {"mode": "foreign"}}),
            );
        }
    }));
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&reports), [Outcome::Failed]);
    let states: Vec<_> = fixture
        .events
        .0
        .iter()
        .filter_map(|event| match event {
            DeployEvent::State(change) => change.to,
            _ => None,
        })
        .collect();
    assert_eq!(
        states,
        [
            DeployState::Creating,
            DeployState::Observed(reports[0].state)
        ]
    );
    assert!(!matches!(reports[0].state, ReleaseState::Ready {}));
    Ok(())
}
