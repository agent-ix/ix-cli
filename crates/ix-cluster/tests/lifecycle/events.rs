// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use ix_cluster::{ClusterCompletion, ClusterEvent, PowerCompletion, PowerState};

use super::*;

#[test]
#[trace("FR-207-AC-1", "FR-207-AC-3", "FR-207-AC-5")]
fn power_events_follow_observed_members_and_status_finishes_without_transitions()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new()?;
    let fixture = status::ready();
    let cluster = fixture.cluster(root.path())?;
    let mut events = Vec::new();
    let stopped = cluster.power_with_events(Power::Stop, None, &mut |event| events.push(event))?;
    assert!(matches!(
        events.as_slice(),
        [
            ClusterEvent::State(enter),
            ClusterEvent::Member(first),
            ClusterEvent::Member(second),
            ClusterEvent::State(exit),
            ClusterEvent::Finished(ClusterCompletion::Power(report))
        ] if enter.to == Some(PowerState::Halting)
            && exit.from == enter.to
            && exit.to == Some(PowerState::Halted)
            && enter.subject == exit.subject
            && [&stopped.nodes[0], &stopped.nodes[1]] == [first, second]
            && report.nodes == stopped.nodes
            && report.code.is_none()
    ));

    events.clear();
    let status = cluster.status_with_events(&mut |event| events.push(event))?;
    assert!(matches!(
        events.as_slice(),
        [ClusterEvent::Finished(ClusterCompletion::Status(Ok(report)))] if report == &status
    ));
    events.clear();
    let inventory = cluster.inventory_with_events(&mut |event| events.push(event))?;
    assert!(matches!(
        events.as_slice(),
        [ClusterEvent::Finished(ClusterCompletion::Inventory(Ok(report)))] if report == &inventory
    ));
    events.clear();
    let started = cluster.power_with_events(Power::Start, None, &mut |event| events.push(event))?;
    assert!(matches!(
        events.as_slice(),
        [
            ClusterEvent::State(enter),
            ClusterEvent::Member(_),
            ClusterEvent::Member(_),
            ClusterEvent::State(exit),
            ClusterEvent::Finished(ClusterCompletion::Power(report))
        ] if enter.from == Some(PowerState::Halted)
            && enter.to == Some(PowerState::Starting)
            && exit.from == enter.to
            && exit.to == Some(PowerState::Ready)
            && report.api_ready == started.api_ready
            && report.code.is_none()
    ));
    let expected_writes = fixture.writes();
    let silent = status::ready();
    let silent_cluster = silent.cluster(root.path())?;
    let (writer, reader) = std::sync::mpsc::channel();
    drop(reader);
    for operation in [Power::Stop, Power::Start] {
        silent_cluster.power_with_events(operation, None, &mut |event| {
            let _ = writer.send(event);
        })?;
    }
    assert_eq!(silent.writes(), expected_writes);
    Ok(())
}

#[test]
#[trace("FR-207-AC-2")]
fn an_unready_node_prevents_a_ready_event_even_when_the_api_answers()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new()?;
    let fixture = status::ready();
    fixture.state.borrow_mut().lists.insert(
        "nodes",
        json!({"items": [
            status::node(CONTROL, true), status::node(WORKER, false),
        ]}),
    );
    let cluster = fixture.cluster(root.path())?;
    let mut events = Vec::new();
    let report = cluster.power_with_events(Power::Start, None, &mut |event| events.push(event))?;
    assert_eq!(report.api_ready, Some(true));
    assert!(!events.iter().any(|event| matches!(
        event, ClusterEvent::State(transition) if transition.to == Some(PowerState::Ready)
    )));
    assert!(events.iter().any(|event| matches!(
        event, ClusterEvent::State(transition) if transition.to == Some(PowerState::Degraded)
    )));
    Ok(())
}

#[test]
#[trace("FR-207-AC-2")]
fn a_refusal_reports_the_code_without_claiming_a_transition()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.state.borrow_mut().fail_list = true;
    let cluster = fixture.cluster(root.path())?;
    let mut events = Vec::new();
    let result = cluster.power_with_events(Power::Stop, None, &mut |event| events.push(event));
    assert!(matches!(result, Err(error) if error.code() == ErrorCode::Provider));
    assert!(matches!(
        events.as_slice(),
        [ClusterEvent::Finished(ClusterCompletion::Power(PowerCompletion {
            code: Some(ErrorCode::Provider),
            nodes,
            api_ready: None,
        }))] if nodes.is_empty()
    ));
    assert!(fixture.writes().is_empty());
    Ok(())
}
