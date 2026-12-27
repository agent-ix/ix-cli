// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Reports every selected-instance exposure and its evidence state.

#![cfg(unix)]
#![allow(clippy::panic, reason = "a failed fixture step fails the test")]

mod support;
#[path = "support/world.rs"]
mod world;

use ix_trace_rs::trace;
use ix_tunnel::{ExposureState, ExposureUnknownReason, PendingKind, StatusSummary};
use support::{HelmFault, ReadFault, Release, TestResult};
use world::{World, selector};

const APPS: &str = "apps";

#[test]
#[trace("FR-212-AC-1")]
fn status_reports_missing_host_and_pending_exposure_without_success() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.cluster.install(APPS, "blog", Release::service());
    world.expose(&selector("docs"), None)??;

    // Replacing the fixture release removes the managed Ingress and its tunnel values.
    world.cluster.install(APPS, "docs", Release::service());
    world.cluster.helm_fault.set(HelmFault::Refused);
    assert!(world.expose(&selector("blog"), None)?.is_err());
    world.cluster.helm_fault.set(HelmFault::None);

    let report = world.status()??;
    let drifted = report
        .exposures
        .iter()
        .find(|row| row.release == "apps/docs")
        .ok_or("status omitted the drifted record")?;
    assert!(matches!(
        &drifted.exposure,
        ExposureState::Drifted { missing_hosts, .. }
            if missing_hosts == &["docs.example.dev".to_owned()]
    ));
    let pending = report
        .exposures
        .iter()
        .find(|row| row.release == "apps/blog")
        .ok_or("status omitted the pending record")?;
    assert_eq!(
        pending.exposure,
        ExposureState::Pending {
            kind: PendingKind::Application,
        }
    );
    assert!(matches!(report.summary, StatusSummary::Warning { .. }));
    Ok(())
}

#[test]
#[trace("FR-212-AC-2")]
fn status_keeps_release_and_ingress_decode_failures_distinct() -> TestResult {
    for (resource, reason) in [
        ("values", ExposureUnknownReason::ReleaseValues),
        ("ingresses.networking", ExposureUnknownReason::Ingress),
    ] {
        let world = World::new()?;
        world.cluster.install(APPS, "docs", Release::service());
        world.expose(&selector("docs"), None)??;
        world.cluster.fail_read(resource, ReadFault::Malformed);
        let report = world.status()??;
        assert_eq!(report.exposures.len(), 1, "{resource}");
        assert_eq!(
            report.exposures.first().map(|row| &row.exposure),
            Some(&ExposureState::Unknown { reason }),
            "{resource}"
        );
        assert!(matches!(report.summary, StatusSummary::Error { .. }));
    }
    Ok(())
}

#[test]
#[trace("FR-212-AC-3")]
fn status_counts_replaced_instance_records_without_changing_them() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    let before = world.state()?;

    world.cluster.recreate();
    let report = world.status()??;
    assert_eq!(report.replaced_instance_records, 1);
    assert_eq!(world.state()?, before);
    Ok(())
}
