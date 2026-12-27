// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Public up and down commands against an isolated target and an unrelated context.

use ix_cluster::ClusterState;
use ix_discovery::{
    Chart, ChartCache, ChartSource, DiscoveryError, DiscoveryMode, GhcrOrganization,
};
use ix_trace_rs::trace;
use serde_json::json;

use super::{Lab, Test, host_turn, text};

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates two disposable clusters"]
#[trace("FR-047-AC-1", "FR-161-AC-2", "FR-161-AC-3")]
fn shorthand_down_halts_releases_without_deleting_the_cluster() -> Test {
    let _turn = host_turn()?;
    let lab = Lab::create()?;
    lab.use_context(&lab.sentinel)?;
    let sentinel = lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?;
    let target_node = Lab::node_id(&lab.target)?;
    let sentinel_node = Lab::node_id(&lab.sentinel)?;

    lab.ix(&["up", "--from-source", "store", "api"])?;
    assert_eq!((lab.revisions("data")?, lab.revisions("apps")?), (1, 1));

    lab.ix(&["down", "--from-source", "store"])?;
    assert_eq!((lab.revisions("data")?, lab.revisions("apps")?), (0, 1));
    assert_eq!(lab.names("data", "deployments")?, "");
    assert_eq!(
        lab.names("apps", "deployments")?.trim(),
        "deployment.apps/api"
    );

    let unconfirmed = lab.ix_with(&lab.kubeconfig(), &["--diagnostics-format=json", "down"])?;
    assert_eq!(unconfirmed.status.code(), Some(1), "{}", text(&unconfirmed));
    assert!(unconfirmed.stdout.is_empty());
    let diagnostic: serde_json::Value = serde_json::from_slice(&unconfirmed.stderr)?;
    assert_eq!(diagnostic.get("kind"), Some(&json!("deploy_unavailable")));
    assert_eq!(lab.revisions("apps")?, 1);

    record_api_chart(&lab)?;
    lab.ix(&["down", "--yes"])?;
    assert_eq!(lab.revisions("apps")?, 0);
    assert_eq!(lab.names("apps", "deployments")?, "");
    assert_eq!(Lab::node_id(&lab.target)?, target_node);

    lab.ix(&["local", "cluster", "down", "--yes"])?;
    assert_eq!(lab.report()?.cluster.state, ClusterState::Absent);
    assert_eq!(Lab::node_id(&lab.sentinel)?, sentinel_node);
    assert_eq!(
        lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?,
        sentinel
    );
    Ok(())
}

struct SingleChart(Chart);

impl ChartSource for SingleChart {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Ok(vec![self.0.clone()])
    }
}

fn record_api_chart(lab: &Lab) -> Test {
    let organization = GhcrOrganization::try_new(
        &std::env::var("IX_ORG").unwrap_or_else(|_| "agent-ix".to_owned()),
    )?;
    // Complete halt resolves recorded service metadata. The service has no child package
    // to fetch, and the exact source chart is already installed in the fixture cluster.
    let chart = serde_json::from_value(json!({
        "pin": {
            "organization": organization,
            "repository": "charts/api",
            "version": "1.0.0",
            "digest": format!("sha256:{}", "a".repeat(64)),
        },
        "metadata": {
            "role": "service",
            "namespace": "apps",
            "title": null,
            "category": null,
            "tags": [],
            "source": null,
            "entry": null,
        }
    }))?;
    ChartCache::new(lab.path("cache/ix/deployments/metadata")).load(
        &SingleChart(chart),
        &organization,
        DiscoveryMode::CacheFirst,
        0,
    )?;
    Ok(())
}
