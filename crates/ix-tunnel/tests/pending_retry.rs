// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Retry deployment preparation after a previous attempt left a provable pending state.

#![cfg(unix)]
#![allow(clippy::panic, reason = "a failed fixture step fails the test")]

mod support;
#[path = "support/world.rs"]
mod world;

use ix_trace_rs::trace;
use serde_json::json;
use support::{Release, TestResult};
use world::{World, selector};

const APPS: &str = "apps";

#[test]
#[trace("FR-129-AC-3", "FR-212-AC-1")]
fn retry_replans_when_pending_release_still_proves_the_prior_route() -> TestResult {
    let world = World::new()?;
    world.cluster.install(APPS, "docs", Release::service());
    world.expose(&selector("docs"), None)??;

    world.set("tunnel.baseDomain", "moved.test")?;
    world.profile.admit_only(&[".example.dev", ".moved.test"]);

    let prepared =
        world.run(|tunnel, keys| tunnel.prepare_deployment(&keys.key(APPS, "docs")))??;
    assert_eq!(
        prepared,
        Some(json!({
            "global": { "tunnelBaseDomains": ["moved.test"] },
            "ix-service": { "ingress": { "exposeOnTunnel": true } },
        }))
    );
    let pending_before_retry = world.exposure()?;
    assert!(pending_before_retry.get("applying").is_some());

    let retry = world.run(|tunnel, keys| tunnel.prepare_deployment(&keys.key(APPS, "docs")))?;
    assert!(
        retry.is_ok(),
        "a release that still proves the prior route must allow preparation retry; got {retry:?}"
    );
    assert_eq!(retry?, prepared);
    assert_eq!(world.exposure()?, pending_before_retry);
    assert_eq!(
        world.cluster.hosts(APPS, "docs", "docs"),
        ["docs.dev.ix", "docs.example.dev"]
    );
    Ok(())
}
