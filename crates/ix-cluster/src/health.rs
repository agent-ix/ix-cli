// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Read-only Kubernetes node and pod status projection (FR-071).

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use ix_trace_rs::implements;
use serde::Deserialize;

use crate::cluster::{PROVIDER_LIMIT, argv, malformed};
use crate::{Cluster, Error, Executor};

/// Observed cluster health with no writes to Kubernetes.
pub struct Health {
    /// Node rows.
    pub nodes: Vec<NodeHealth>,
    /// Pods whose phase is neither Running nor Succeeded.
    pub unhealthy_pods: Vec<PodHealth>,
}

/// One observed node.
pub struct NodeHealth {
    /// Kubernetes node name.
    pub name: String,
    /// Display role inferred using the shipped `NoSchedule` convention.
    pub control_plane: bool,
    /// Whether the Ready condition is True.
    pub ready: bool,
    /// Hours or days since creation.
    pub age: String,
}

/// An observed unhealthy pod.
pub struct PodHealth {
    /// Kubernetes namespace.
    pub namespace: String,
    /// Kubernetes pod name.
    pub name: String,
    /// Kubernetes phase, or Unknown if absent.
    pub phase: String,
    /// Sum of observed container restarts.
    pub restarts: u64,
}

impl<E: Executor> Cluster<'_, E> {
    /// Read both health projections under the same verified context.
    ///
    /// # Errors
    /// Returns a target, API or decoding error when either observation is unavailable.
    #[implements("FR-071-AC-1", "FR-071-AC-2", "FR-071-AC-3")]
    pub fn health(&self) -> Result<Health, Error> {
        self.existing()?;
        let context = self.context()?;
        let nodes = self.kube(
            &context,
            &argv(["get", "nodes", "-o", "json"]),
            &[],
            PROVIDER_LIMIT,
        )?;
        let pods = self.kube(
            &context,
            &argv(["get", "pods", "-A", "-o", "json"]),
            &[],
            PROVIDER_LIMIT,
        )?;
        from_responses(&nodes, &pods, SystemTime::now())
    }
}

fn from_responses(nodes: &[u8], pods: &[u8], now: SystemTime) -> Result<Health, Error> {
    let nodes: List<Node> = serde_json::from_slice(nodes).map_err(|_| malformed())?;
    let pods: List<Pod> = serde_json::from_slice(pods).map_err(|_| malformed())?;
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| malformed())?
        .as_secs();
    let mut node_health = Vec::new();
    for node in nodes.items {
        let created: jiff::Timestamp = node
            .metadata
            .creation_timestamp
            .parse()
            .map_err(|_| malformed())?;
        let elapsed = now.saturating_sub(u64::try_from(created.as_second()).unwrap_or_default());
        node_health.push(NodeHealth {
            name: node.metadata.name,
            control_plane: node
                .spec
                .taints
                .iter()
                .any(|taint| taint.effect == "NoSchedule"),
            ready: node
                .status
                .conditions
                .iter()
                .any(|condition| condition.kind == "Ready" && condition.status == "True"),
            age: if elapsed >= 86_400 {
                format!("{}d", elapsed / 86_400)
            } else {
                format!("{}h", elapsed / 3_600)
            },
        });
    }
    let mut unhealthy = Vec::new();
    for pod in pods.items {
        let phase = pod.status.phase.unwrap_or_else(|| "Unknown".into());
        if matches!(phase.as_str(), "Running" | "Succeeded") {
            continue;
        }
        let restarts = pod
            .status
            .container_statuses
            .iter()
            .try_fold(0_u64, |sum, status| sum.checked_add(status.restart_count))
            .ok_or_else(malformed)?;
        unhealthy.push(PodHealth {
            namespace: pod.metadata.namespace,
            name: pod.metadata.name,
            phase,
            restarts,
        });
    }
    Ok(Health {
        nodes: node_health,
        unhealthy_pods: unhealthy,
    })
}

#[derive(Deserialize)]
struct List<T> {
    items: Vec<T>,
}

#[derive(Deserialize)]
struct Node {
    metadata: NodeMetadata,
    #[serde(default)]
    spec: NodeSpec,
    status: NodeStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeMetadata {
    name: String,
    creation_timestamp: String,
}

#[derive(Deserialize, Default)]
struct NodeSpec {
    #[serde(default)]
    taints: Vec<Taint>,
}

#[derive(Deserialize)]
struct Taint {
    effect: String,
}

#[derive(Deserialize)]
struct NodeStatus {
    #[serde(default)]
    conditions: Vec<NodeCondition>,
    #[serde(default, rename = "addresses")]
    addresses: Vec<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct NodeCondition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
}

#[derive(Deserialize)]
struct Pod {
    metadata: PodMetadata,
    status: PodStatus,
}

#[derive(Deserialize)]
struct PodMetadata {
    name: String,
    namespace: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodStatus {
    phase: Option<String>,
    #[serde(default)]
    container_statuses: Vec<ContainerStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContainerStatus {
    restart_count: u64,
}

pub(crate) fn internal_ip(nodes: &[u8]) -> Result<Option<std::net::IpAddr>, Error> {
    let nodes: List<Node> = serde_json::from_slice(nodes).map_err(|_| malformed())?;
    let address = nodes
        .items
        .iter()
        .flat_map(|node| &node.status.addresses)
        .find(|address| address.get("type").is_some_and(|kind| kind == "InternalIP"))
        .and_then(|address| address.get("address"));
    address
        .map(|address| address.parse().map_err(|_| malformed()))
        .transpose()
}
