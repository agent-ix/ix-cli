// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Observation-led recovery of partial kind image loads (FR-110).

use std::collections::BTreeSet;

use ix_marketplace::ArtifactDigest;
use ix_trace_rs::implements;
use serde::Serialize;

use crate::{DeployError, DeployErrorCode};

/// Image identity observed in one bound node's runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodeImage {
    /// Reference resolves to an exact image.
    Present(ArtifactDigest),
    /// Reference is absent on that exact node.
    Absent,
}

/// State of an individual required node after reconciliation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeLoad {
    /// The node's effective image matches the verified build.
    Verified,
    /// An observation established that a load is required.
    Missing,
    /// The node or its effective image could not be verified.
    Indeterminate,
}

/// Result for one immutable kind node identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct NodeLoadReport {
    /// Identity taken from the bound cluster snapshot.
    pub node: String,
    /// Image evidence on the selected node.
    pub state: NodeLoad,
}

/// Bound node runtime operations for a captured and verified local build.
pub trait LocalImageRuntime {
    /// Observe the complete immutable membership that can run this workload.
    ///
    /// # Errors
    /// Fails when membership or scheduling scope cannot be verified.
    fn nodes(&mut self) -> Result<BTreeSet<String>, DeployError>;

    /// Read the effective image reference in one observed node.
    ///
    /// # Errors
    /// Fails when the node or its image state is unreadable.
    fn observe(&mut self, node: &str) -> Result<NodeImage, DeployError>;

    /// Import only the exact verified artifact into one observed node.
    ///
    /// # Errors
    /// Fails when the node changed or provider completion was not confirmed.
    fn import(&mut self, node: &str, image: &ArtifactDigest) -> Result<(), DeployError>;
}

/// Reconcile the exact build on every bound node before Helm or restart.
///
/// Unknown or replaced nodes stop further writes. A lost import reply is
/// classified from a new observation of that node.
///
/// # Errors
/// Returns an indeterminate error if the original membership cannot be established.
#[implements("FR-110-AC-4", "FR-111-AC-4")]
pub fn reconcile_local_image(
    runtime: &mut impl LocalImageRuntime,
    expected_nodes: &BTreeSet<String>,
    expected_image: &ArtifactDigest,
) -> Result<Vec<NodeLoadReport>, DeployError> {
    verify_membership(runtime, expected_nodes)?;
    let mut reports = expected_nodes
        .iter()
        .map(|node| NodeLoadReport {
            node: node.clone(),
            state: node_state(runtime, node, expected_image),
        })
        .collect::<Vec<_>>();
    if reports
        .iter()
        .any(|report| report.state == NodeLoad::Indeterminate)
    {
        return Ok(reports);
    }
    for report in &mut reports {
        if report.state == NodeLoad::Verified {
            continue;
        }
        verify_membership(runtime, expected_nodes)?;
        let _ = runtime.import(&report.node, expected_image);
        report.state = node_state(runtime, &report.node, expected_image);
        if report.state != NodeLoad::Verified {
            return Ok(reports);
        }
    }
    verify_membership(runtime, expected_nodes)?;
    for report in &mut reports {
        report.state = node_state(runtime, &report.node, expected_image);
    }
    Ok(reports)
}

fn verify_membership(
    runtime: &mut impl LocalImageRuntime,
    expected: &BTreeSet<String>,
) -> Result<(), DeployError> {
    if expected.is_empty() || runtime.nodes()? != *expected {
        return Err(DeployError::new(
            DeployErrorCode::Indeterminate,
            "The bound source workload node set changed.",
        ));
    }
    Ok(())
}

fn node_state(
    runtime: &mut impl LocalImageRuntime,
    node: &str,
    image: &ArtifactDigest,
) -> NodeLoad {
    match runtime.observe(node) {
        Ok(NodeImage::Present(actual)) if actual == *image => NodeLoad::Verified,
        Ok(NodeImage::Absent | NodeImage::Present(_)) => NodeLoad::Missing,
        Err(_) => NodeLoad::Indeterminate,
    }
}
