// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Text and JSON rendering of the shared tunnel status contract.

use ix_trace_rs::trace;
use ix_tunnel::{ExposureState, ExposureUnknownReason, StatusSummary, TunnelStatus};

use super::{Release, TestResult, World};

#[test]
#[trace("FR-212-AC-4")]
fn ready_and_proven_status_uses_the_same_typed_report_in_text_and_json() -> TestResult {
    let world = World::new()?;
    world.cluster.install("apps", "docs", Release::service());
    let exposed = world.run(&["expose", "docs"])?;
    assert_eq!(
        exposed.exit,
        std::process::ExitCode::SUCCESS,
        "{}",
        exposed.stderr
    );
    let started = world.run(&["up"])?;
    assert_eq!(
        started.exit,
        std::process::ExitCode::SUCCESS,
        "{}",
        started.stderr
    );

    let text = world.run(&["status"])?;
    assert_eq!(
        text.exit,
        std::process::ExitCode::SUCCESS,
        "{}",
        text.stderr
    );
    assert!(
        text.stdout
            .contains("The connector and exposures are ready.")
    );
    assert!(text.stdout.contains("apps/docs"));
    assert!(text.stdout.contains("active and proven"));

    let json = world.run(&["status", "--json"])?;
    assert_eq!(
        json.exit,
        std::process::ExitCode::SUCCESS,
        "{}",
        json.stderr
    );
    let report: TunnelStatus = serde_json::from_str(&json.stdout)?;
    assert_eq!(report.summary, StatusSummary::Success);
    let states: Vec<_> = report.exposures.iter().map(|row| &row.exposure).collect();
    assert_eq!(states, [&ExposureState::Proven]);
    Ok(())
}

#[test]
#[trace("FR-212-AC-1")]
fn drifted_and_pending_status_is_a_warning_without_success_text() -> TestResult {
    let world = World::new()?;
    world.cluster.install("apps", "docs", Release::service());
    world.cluster.install("apps", "blog", Release::service());
    assert_eq!(world.run(&["up"])?.exit, std::process::ExitCode::SUCCESS);
    assert_eq!(
        world.run(&["expose", "docs"])?.exit,
        std::process::ExitCode::SUCCESS
    );
    world.cluster.install("apps", "docs", Release::service());
    world
        .cluster
        .helm_fault
        .set(super::support::HelmFault::Refused);
    assert_eq!(
        world.run(&["expose", "blog"])?.exit,
        std::process::ExitCode::FAILURE
    );
    world
        .cluster
        .helm_fault
        .set(super::support::HelmFault::None);

    let status = world.run(&["status"])?;
    assert_eq!(
        status.exit,
        std::process::ExitCode::SUCCESS,
        "{}",
        status.stderr
    );
    assert!(status.stdout.contains("drifted: missing docs.example.dev"));
    assert!(status.stdout.contains("application exposure pending"));
    assert!(
        status
            .stdout
            .contains("One or more recorded exposures are not proven.")
    );
    assert!(
        !status
            .stdout
            .contains("The connector and exposures are ready.")
    );
    Ok(())
}

#[test]
#[trace("FR-212-AC-2")]
fn undecodable_status_evidence_exits_one_with_distinct_reasons() -> TestResult {
    for (resource, reason) in [
        ("values", ExposureUnknownReason::ReleaseValues),
        ("ingresses.networking", ExposureUnknownReason::Ingress),
    ] {
        let world = World::new()?;
        world.cluster.install("apps", "docs", Release::service());
        assert_eq!(
            world.run(&["expose", "docs"])?.exit,
            std::process::ExitCode::SUCCESS
        );
        world
            .cluster
            .fail_read(resource, super::support::ReadFault::Malformed);
        let status = world.run(&["status", "--json"])?;
        assert_eq!(status.exit, std::process::ExitCode::FAILURE, "{resource}");
        let report: TunnelStatus = serde_json::from_str(&status.stdout)?;
        assert_eq!(
            report.exposures.first().map(|row| &row.exposure),
            Some(&ExposureState::Unknown { reason }),
            "{resource}"
        );
        assert!(matches!(report.summary, StatusSummary::Error { .. }));
    }
    Ok(())
}
