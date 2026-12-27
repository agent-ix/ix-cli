// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exact event order and durable evidence for tunnel exposure operations (FR-207).

#![cfg(unix)]
#![allow(clippy::panic, reason = "a failed fixture step fails the test")]

mod support;
#[path = "support/world.rs"]
mod world;

use ix_lifecycle::EventSink;
use ix_trace_rs::trace;
use ix_tunnel::{
    ExposureLifecycleState as State, TunnelEvent, TunnelOperation, TunnelOutcome, TunnelReport,
};
use std::io::{self, Write};
use std::path::Path;
use support::{HelmFault, Release, TestResult};
use world::{World, legacy, selector};

const APPS: &str = "apps";

#[test]
#[trace("FR-207-AC-1", "FR-207-AC-5")]
fn expose_and_unexpose_emit_evidenced_ordered_transitions_and_finished() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    let mut events = Vec::new();
    let exposed = world.run(|tunnel, _| {
        tunnel.expose_with_events(&selector("docs"), None, &mut |event| events.push(event))
    })??;
    assert_eq!(exposed.host.as_str(), "docs.example.dev");
    assert_eq!(events.len(), 3);
    assert!(
        matches!(events.first(), Some(TunnelEvent::Exposure(transition))
        if transition.from == State::Unexposed && transition.to == State::Applying)
    );
    assert!(
        matches!(events.get(1), Some(TunnelEvent::Exposure(transition))
        if transition.from == State::Applying && transition.to == State::Active)
    );
    assert!(matches!(events.last(), Some(TunnelEvent::Finished(report))
        if matches!(&**report, TunnelReport {
            operation: TunnelOperation::Expose,
            exposure: Some(State::Active),
            outcome: Some(TunnelOutcome::Applied),
            host: Some(host),
            error: None,
            ..
        } if host == "docs.example.dev")));

    events.clear();
    let removed = world.run(|tunnel, _| {
        tunnel.unexpose_with_events(&selector("docs"), &mut |event| events.push(event))
    })??;
    assert_eq!(removed.hosts.len(), 1);
    assert!(matches!(events.as_slice(), [
        TunnelEvent::Exposure(first),
        TunnelEvent::Exposure(second),
        TunnelEvent::Finished(report),
    ] if first.from == State::Active && first.to == State::Removing
        && second.from == State::Removing && second.to == State::Unexposed
        && matches!(&**report, TunnelReport {
            operation: TunnelOperation::Unexpose,
            exposure: Some(State::Unexposed),
            error: None,
            ..
        })));
    Ok(())
}

struct ClosedWriter;

impl Write for ClosedWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
    }
}

struct ClosedSink(ClosedWriter);

impl EventSink<TunnelEvent> for ClosedSink {
    fn emit(&mut self, event: TunnelEvent) {
        let _ = write!(self.0, "{event:?}");
    }
}

#[test]
#[trace("FR-207-AC-3")]
fn closed_event_consumer_does_not_change_provider_requests_or_result() -> TestResult {
    let without_consumer = World::new()?;
    let with_closed_consumer = World::new()?;
    for world in [&without_consumer, &with_closed_consumer] {
        world.cluster.install(APPS, "docs", Release::service());
    }
    let expected = without_consumer.expose(&selector("docs"), None)??;
    let mut sink = ClosedSink(ClosedWriter);
    let observed = with_closed_consumer
        .run(|tunnel, _| tunnel.expose_with_events(&selector("docs"), None, &mut sink))??;
    assert_eq!(observed, expected);
    let normalize = |world: &World| {
        world
            .cluster
            .writes()
            .into_iter()
            .map(|mut call| {
                call.args = call
                    .args
                    .into_iter()
                    .map(|arg| {
                        if arg.ends_with("/chart") {
                            "<fixture-chart>".to_owned()
                        } else if arg.contains("/ix-tunnel-")
                            && Path::new(&arg).extension() == Some("json".as_ref())
                        {
                            "<fixture-values>".to_owned()
                        } else {
                            arg
                        }
                    })
                    .collect();
                call
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        normalize(&with_closed_consumer),
        normalize(&without_consumer)
    );
    assert_eq!(with_closed_consumer.state()?, without_consumer.state()?);
    Ok(())
}

#[test]
#[trace("FR-207-AC-2")]
fn failed_write_finishes_with_the_persisted_pending_state_and_error_code() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.cluster.helm_fault.set(HelmFault::Refused);
    let mut events = Vec::new();
    let result = world.run(|tunnel, _| {
        tunnel.expose_with_events(&selector("docs"), None, &mut |event| events.push(event))
    })?;
    assert!(result.is_err());
    assert!(world.exposure()?.get("applying").is_some());
    assert!(matches!(events.as_slice(), [
        TunnelEvent::Exposure(transition),
        TunnelEvent::Finished(report),
    ] if transition.from == State::Unexposed && transition.to == State::Applying
        && matches!(&**report, TunnelReport {
            operation: TunnelOperation::Expose,
            exposure: Some(State::Applying),
            error: Some(code),
            ..
        } if code == "tunnel_provider_failed")));
    Ok(())
}

#[test]
#[trace("FR-207-AC-2")]
fn a_persisted_active_record_is_not_echoed_without_live_proof() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world
        .cluster
        .fail_read("ingresses.networking", support::ReadFault::Denied);

    let mut events = Vec::new();
    let result = world.run(|tunnel, _| {
        tunnel.expose_with_events(&selector("docs"), None, &mut |event| events.push(event))
    })?;
    assert!(result.is_err());
    assert!(matches!(
        events.last(),
        Some(TunnelEvent::Finished(report)) if matches!(&**report, TunnelReport {
            operation: TunnelOperation::Expose,
            exposure: None,
            error: Some(_),
            ..
        })
    ));
    Ok(())
}

#[test]
#[trace("FR-207-AC-1")]
fn a_drifted_active_record_transitions_from_the_observed_state() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world.cluster.install(APPS, "docs", Release::service());
    let mut events = Vec::new();
    world.run(|tunnel, _| {
        tunnel.expose_with_events(&selector("docs"), None, &mut |event| events.push(event))
    })??;
    assert!(
        matches!(events.first(), Some(TunnelEvent::Exposure(transition))
        if transition.from == State::Drifted && transition.to == State::Applying)
    );
    assert!(
        matches!(events.get(1), Some(TunnelEvent::Exposure(transition))
        if transition.from == State::Applying && transition.to == State::Active)
    );
    Ok(())
}

#[test]
#[trace("FR-207-AC-1")]
fn unexpose_of_a_legacy_route_starts_from_unexposed() -> TestResult {
    let world = World::new()?;
    world.set_legacy("docs", None)?;
    world.cluster.install(
        APPS,
        "docs",
        Release::service()
            .set(
                "/global/tunnelBaseDomains",
                serde_json::json!(["example.dev"]),
            )
            .set(
                "/ix-service/ingress/exposeOnTunnel",
                serde_json::json!(true),
            ),
    );
    let mut events = Vec::new();
    world.run(|tunnel, _| {
        tunnel.unexpose_with_events(&legacy("docs", "dev/apps"), &mut |event| {
            events.push(event);
        })
    })??;
    assert!(
        matches!(events.first(), Some(TunnelEvent::Exposure(transition))
        if transition.from == State::Unexposed && transition.to == State::Removing)
    );
    Ok(())
}

#[test]
#[trace("FR-207-AC-5")]
fn status_read_emits_only_finished() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    let before = world.state()?;
    let mut events = Vec::new();
    let status =
        world.run(|tunnel, _| tunnel.status_with_events(&mut |event| events.push(event)))??;
    assert_eq!(world.state()?, before);
    assert_eq!(events.len(), 1);
    assert!(matches!(events.as_slice(), [TunnelEvent::Finished(report)]
        if report.operation == TunnelOperation::Status
            && report.status.as_ref() == Some(&status)
            && report.exposure.is_none()));
    Ok(())
}
