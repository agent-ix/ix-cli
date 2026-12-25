// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable exposure removal.

#![cfg(unix)]
#![allow(clippy::panic, reason = "a failed fixture step fails the test")]

mod support;
#[path = "support/world.rs"]
mod world;

use ix_trace_rs::trace;
use ix_tunnel::{ErrorCode, RowOutcome};
use serde_json::{Value, json};
use support::{HelmFault, Release, TestResult, foreign_ingress, seal};
use world::{World, in_namespace, legacy, outcome, selector};

const APPS: &str = "apps";

fn code<T>(result: &Result<T, ix_tunnel::Error>) -> Option<ErrorCode> {
    result.as_ref().err().map(ix_tunnel::Error::code)
}

fn legacy_applied() -> Release {
    Release::service()
        .set("/global/tunnelBaseDomains", json!(["example.dev"]))
        .set("/ix-service/ingress/exposeOnTunnel", json!(true))
        .set("/ix-service/ingress/extraHosts", json!(["old.example.net"]))
}

#[test]
#[trace("FR-128-AC-1", "FR-055-AC-5")]
fn a_legacy_exposure_is_cleared_before_helm() -> TestResult {
    let world = World::new()?;
    world.set_legacy("docs", Some("old.example.net"))?;
    world.cluster.install(APPS, "docs", legacy_applied());
    assert_eq!(
        code(&world.unexpose(&selector("docs"))?),
        Some(ErrorCode::Conflict)
    );
    let changed = world.run(|tunnel, _| {
        world
            .set_legacy("docs", None)
            .unwrap_or_else(|error| panic!("{error}"));
        tunnel.unexpose(&legacy("docs", "dev/apps"))
    })?;
    assert_eq!(code(&changed), Some(ErrorCode::Conflict));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert_eq!(world.state()?, Value::Null);

    world.set_legacy("docs", Some("old.example.net"))?;
    let shared = world.legacy_entries()?;
    assert!(world.unexpose(&selector("docs"))?.is_err());
    assert_eq!(world.legacy_entries()?, shared);
    world.cluster.helm_fault.set(HelmFault::Refused);
    assert!(world.unexpose(&legacy("docs", "dev/apps"))?.is_err());
    // Helm failed, yet the npm reader no longer finds the entry.
    assert_eq!(world.legacy_entries()?, json!({}));
    assert!(world.exposure()?.get("removing").is_some());
    let removed = world.unexpose(&selector("docs"))??;
    assert_eq!(removed.hosts.len(), 2);
    assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), ["docs.dev.ix"]);
    // An npm tunnel start exposes the shared entries, and none is left.
    assert_eq!(world.legacy_entries()?, json!({}));
    assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
    Ok(())
}

#[test]
#[trace("FR-128-AC-1", "FR-128-AC-4")]
fn ambiguous_legacy_ownership_is_refused() -> TestResult {
    let world = World::new()?;
    world.set_legacy("docs", Some("other.example.net"))?;
    world.cluster.install(APPS, "docs", legacy_applied());
    let refused = world.unexpose(&legacy("docs", "dev/apps"))?;
    assert_eq!(code(&refused), Some(ErrorCode::Conflict));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert_eq!(world.state()?, Value::Null);
    assert_ne!(world.legacy_entries()?, json!({}));
    Ok(())
}

#[test]
#[trace("FR-128-AC-1")]
fn a_failed_marker_or_settings_write_stops_before_helm() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world.cluster.reset_calls();
    let state = world.user_root().join("tunnel");
    seal(&state, true);
    let failed = world.unexpose(&selector("docs"))?;
    seal(&state, false);
    assert_eq!(code(&failed), Some(ErrorCode::State));
    assert!(world.exposure()?.get("active").is_some());

    let world = World::new()?;
    world.set_legacy("docs", None)?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&legacy("docs", "dev/apps"), None)??;
    world.cluster.reset_calls();
    let settings = world.user_root().join("config.d");
    let failed = world.run(|tunnel, _| {
        seal(&settings, true);
        tunnel.unexpose(&selector("docs"))
    })?;
    seal(&settings, false);
    assert_eq!(code(&failed), Some(ErrorCode::State));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-128-AC-2", "FR-129-AC-3", "FR-055-AC-4")]
fn an_interrupted_removal_is_finished_and_never_restored() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world.cluster.helm_fault.set(HelmFault::Interrupted);
    assert_eq!(
        code(&world.unexpose(&selector("docs"))?),
        Some(ErrorCode::Interrupted)
    );
    assert!(world.exposure()?.get("removing").is_some());
    world.cluster.reset_calls();
    let status = world.status()??;
    assert_eq!(status.pending.len(), 1);
    assert_eq!(status.hosts, [] as [ix_tunnel::ObservedHost; 0]);
    assert_eq!(
        code(&world.expose(&selector("docs"), None)?),
        Some(ErrorCode::Pending)
    );
    let overlay =
        world.run(|tunnel, keys| tunnel.prepare_deployment(&keys.key(APPS, "docs")))??;
    assert_eq!(overlay, None);
    let report = world.up()??;
    assert_eq!(outcome(&report.rows, "docs"), Some(&RowOutcome::Removed));
    assert_eq!(world.route_writes(), [] as [Value; 0]);
    assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), ["docs.dev.ix"]);
    assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
    assert_eq!(
        code(&world.unexpose(&selector("docs"))?),
        Some(ErrorCode::Absent)
    );
    Ok(())
}

#[test]
#[trace("FR-128-AC-2", "FR-129-AC-3")]
fn a_deployment_settles_a_recorded_removal() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world.cluster.helm_fault.set(HelmFault::Refused);
    assert!(world.unexpose(&selector("docs"))?.is_err());
    world.cluster.reset_calls();
    world.run(|tunnel, keys| tunnel.finish_deployment(&keys.key(APPS, "docs")))??;
    assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), ["docs.dev.ix"]);
    assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
    Ok(())
}

#[test]
#[trace("FR-128-AC-3")]
fn removal_takes_exactly_the_owned_parts() -> TestResult {
    let world = World::new()?;
    let entries = &world.profile.entries;
    entries
        .borrow_mut()
        .insert("portal".to_owned(), "web".to_owned());
    world.cluster.install(APPS, "portal", Release::umbrella());
    world.cluster.install("team", "portal", Release::umbrella());
    let foreign = foreign_ingress("neighbor", Some("neighbor.example.dev"));
    world.cluster.foreign_ingresses.borrow_mut().push(foreign);
    world.expose(&in_namespace("portal", APPS), None)??;

    // Later the operator publishes the sibling and adds a host by hand.
    let release = world
        .cluster
        .release(APPS, "portal")
        .ok_or("missing release")?;
    let release = release
        .set("/api/ix-service/ingress/exposeOnTunnel", json!(true))
        .set(
            "/web/ix-service/ingress/extraHosts",
            json!(["hand.example.dev"]),
        );
    world.cluster.install(APPS, "portal", release);
    // The recorded domain is removed even after the setting moved on.
    world.set("tunnel.baseDomain", "moved.test")?;
    world.cluster.reset_calls();
    world.unexpose(&in_namespace("portal", APPS))??;
    assert_eq!(
        world.route_writes(),
        [json!({ "web": { "ix-service": { "ingress": { "exposeOnTunnel": false } } } })]
    );
    assert_eq!(
        world.cluster.hosts(APPS, "portal", "portal-web"),
        ["portal-web.dev.ix", "hand.example.dev"]
    );
    assert_eq!(
        world.cluster.hosts(APPS, "portal", "portal-api"),
        ["portal-api.dev.ix", "portal-api.example.dev"]
    );
    Ok(())
}

#[test]
#[trace("FR-128-AC-4")]
fn removal_resolves_an_uncertain_replacement() -> TestResult {
    for (fault, removable) in [
        (HelmFault::Refused, true),
        (HelmFault::Rejected, true),
        (HelmFault::RejectedLate, false),
        (HelmFault::LostReply, true),
        (HelmFault::Partial, false),
    ] {
        let world = World::new()?;
        let release = Release::service().set(
            "/ix-service/ingress/extraHosts",
            json!(["operator.example.net"]),
        );
        world.cluster.install(APPS, "docs", release);
        world.expose(&selector("docs"), None)??;
        world.cluster.helm_fault.set(fault);
        assert!(
            world
                .expose(&selector("docs"), Some("next.example.dev"))?
                .is_err()
        );
        let pending = world.exposure()?;
        // Proven cleanup does not need an admission to create the route.
        *world.profile.suffixes.borrow_mut() = None;
        world.cluster.reset_calls();
        let removed = world.unexpose(&selector("docs"))?;
        if removable {
            assert_eq!(removed?.hosts.len(), 1, "{fault:?}");
            assert_eq!(
                world.cluster.hosts(APPS, "docs", "docs"),
                ["docs.dev.ix", "operator.example.net"],
                "{fault:?}"
            );
            assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
        } else {
            assert_eq!(code(&removed), Some(ErrorCode::Pending));
            assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
            assert_eq!(world.exposure()?, pending);
        }
    }
    Ok(())
}

#[test]
#[trace("FR-126-AC-1", "FR-128-AC-3")]
fn an_uninstalled_release_can_still_be_unexposed() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world.cluster.uninstall(APPS, "docs");
    world.cluster.reset_calls();
    let removed = world.unexpose(&selector("docs"))??;
    assert_eq!(removed.key.namespace.as_str(), APPS);
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
    Ok(())
}

#[test]
#[trace("FR-127-AC-5", "FR-128-AC-2")]
fn a_rejected_removal_can_be_repeated() -> TestResult {
    for fault in [HelmFault::Rejected, HelmFault::RejectedLate] {
        let world = World::new()?;
        world.cluster.install(APPS, "docs", Release::service());
        world.expose(&selector("docs"), None)??;
        world.cluster.helm_fault.set(fault);
        assert!(world.unexpose(&selector("docs"))?.is_err());
        assert!(world.exposure()?.get("removing").is_some());
        world.unexpose(&selector("docs"))??;
        assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), ["docs.dev.ix"]);
        assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
    }
    Ok(())
}

#[test]
#[trace("FR-126-AC-4")]
fn records_of_a_recreated_cluster_end_with_unexpose() -> TestResult {
    let recreated = |hostname: Option<&str>| -> Result<World, Box<dyn std::error::Error>> {
        let world = World::new()?;
        world.set_legacy("docs", hostname)?;
        world.cluster.install(APPS, "docs", Release::service());
        world.expose(&legacy("docs", "dev/apps"), None)??;
        world.cluster.recreate();
        world.cluster.install(APPS, "docs", Release::service());
        Ok(world)
    };
    for rebound in [false, true] {
        let world = recreated(None)?;
        let report = world.up()??;
        let skipped = report
            .rows
            .iter()
            .filter(|row| matches!(row.outcome, RowOutcome::Skipped(_)));
        assert_eq!(skipped.count(), 2);
        assert_eq!(world.status()??.unresolved_legacy, ["docs"]);
        assert_eq!(
            code(&world.unexpose(&selector("docs"))?),
            Some(ErrorCode::Conflict)
        );
        if rebound {
            world.expose(&legacy("docs", "dev/apps"), None)??;
            world.unexpose(&selector("docs"))??;
        } else {
            world.unexpose(&legacy("docs", "dev/apps"))??;
        }
        assert_eq!(world.legacy_entries()?, json!({}));
        assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
        assert_eq!(world.cluster.hosts(APPS, "docs", "docs"), ["docs.dev.ix"]);
    }

    // Without a shared entry, only the old record is left to delete.
    let world = recreated(None)?;
    world.set("tunnel.exposed", "{}")?;
    world.cluster.uninstall(APPS, "docs");
    world.cluster.reset_calls();
    assert_eq!(world.unexpose(&selector("docs"))??.hosts, []);
    assert_eq!(world.state()?.get("exposures"), Some(&json!([])));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);

    // A cluster of another name is no replacement.
    let world = recreated(None)?;
    let other = support::Fixture::new("other");
    other.install(APPS, "docs", Release::service());
    let refused = world.run_on(&other, |tunnel, _| {
        tunnel.expose(&legacy("docs", "other/apps"), None)
    })?;
    assert_eq!(code(&refused), Some(ErrorCode::Conflict));
    assert_eq!(other.write_lines(), [] as [String; 0]);
    Ok(())
}
