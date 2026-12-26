// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Public up and down commands against an isolated target and an unrelated context.

use ix_cluster::ClusterState;
use ix_trace_rs::trace;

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

    let unconfirmed = lab.ix_with(&lab.kubeconfig(), &["down"])?;
    assert!(unconfirmed.status.success(), "{}", text(&unconfirmed));
    assert!(text(&unconfirmed).contains("Cancelled. No releases uninstalled."));
    assert_eq!(lab.revisions("apps")?, 1);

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
