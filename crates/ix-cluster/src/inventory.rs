// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The report of what runs in a local cluster, and its read-only observation (FR-190).
//!
//! These types are the one contract of the report: the reader builds them, the host writes
//! them, and `docs/schemas/local-report.schema.json` publishes them.

mod assemble;

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::status::Probe;
use crate::{
    Cluster, ClusterStatus, Error, ErrorCode, Executor, Holder, Observed, ReleaseState,
    UnreadableReason,
};

/// Version of the report contract.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// One container image of an app.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// Image reference of the workload template.
    pub reference: String,
    /// Digest that the running pods report.
    pub digest: Observed<String>,
}

/// One storage claim that an app mounts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    /// Name of the `PersistentVolumeClaim`.
    pub claim: String,
    /// Claim phase.
    pub phase: Observed<String>,
    /// Provisioned capacity.
    pub capacity: Observed<String>,
}

/// One address at which an app is served.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Address {
    /// Host of an ingress rule.
    Ingress {
        /// Host name.
        host: String,
    },
    /// Cluster-internal Service port.
    Service {
        /// Service name.
        name: String,
        /// Service port.
        port: u16,
    },
}

/// One app that runs in the cluster.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// Stable app name: the Helm release name where there is one.
    pub name: String,
    /// Kubernetes namespace.
    pub namespace: String,
    /// Release state.
    pub state: ReleaseState,
    /// Chart version.
    pub version: Observed<String>,
    /// Container images.
    pub images: Vec<Image>,
    /// Mounted storage claims.
    pub volumes: Observed<Vec<Volume>>,
    /// Ingress hosts and Service ports.
    pub addresses: Observed<Vec<Address>>,
}

/// The one document of the local status commands.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalReport {
    /// Contract version.
    pub schema_version: u32,
    /// Selected cluster.
    pub cluster: ClusterStatus,
    /// Running apps.
    pub apps: Observed<Vec<App>>,
}

impl App {
    fn complete(&self) -> bool {
        !matches!(self.state, ReleaseState::Unknown { .. })
            && !self.version.failed()
            && !self.images.iter().any(|image| image.digest.failed())
            && !self.addresses.failed()
            && match &self.volumes {
                Observed::Read { value } => !value
                    .iter()
                    .any(|volume| volume.phase.failed() || volume.capacity.failed()),
                volumes => !volumes.failed(),
            }
    }
}

impl LocalReport {
    /// Report a target whose provider could not be verified.
    #[must_use]
    pub fn unverified(name: impl Into<String>, code: ErrorCode) -> Self {
        Self::of(
            ClusterStatus::unverified(name, Holder::Unknown, code),
            Observed::Unreadable {
                reason: UnreadableReason::ClusterUnreadable,
            },
        )
    }

    fn of(cluster: ClusterStatus, apps: Observed<Vec<App>>) -> Self {
        Self {
            schema_version: REPORT_SCHEMA_VERSION,
            cluster,
            apps,
        }
    }

    /// Whether every read of the report succeeded.
    #[must_use]
    #[implements("FR-190-AC-3")]
    pub fn complete(&self) -> bool {
        self.cluster.complete()
            && match &self.apps {
                Observed::Read { value } => value.iter().all(App::complete),
                apps => !apps.failed(),
            }
    }
}

impl<E: Executor> Cluster<'_, E> {
    /// Observe the cluster and its apps. A failed read is part of the report, not an error.
    ///
    /// # Errors
    /// Returns only an interruption.
    #[implements(
        "FR-190-AC-2",
        "FR-190-AC-4",
        "FR-190-AC-5",
        "FR-209-AC-3",
        "FR-209-AC-5"
    )]
    pub fn inventory(&self) -> Result<LocalReport, Error> {
        let Probe { status, api } = self.probe()?;
        let Some((context, pods)) = api else {
            let apps = match &status.nodes {
                Observed::NotRead { reason } => Observed::NotRead { reason: *reason },
                _ => Observed::Unreadable {
                    reason: UnreadableReason::ClusterUnreadable,
                },
            };
            return Ok(LocalReport::of(status, apps));
        };
        let read = |kind| {
            self.read_list(&context, ["get", kind, "-A", "-o", "json"])
                .map(assemble::decoded)
        };
        let responses = assemble::Responses {
            workloads: read("deployments,statefulsets,daemonsets")?,
            replica_sets: read("replicasets")?,
            pods: assemble::decoded(pods),
            claims: read("persistentvolumeclaims")?,
            services: read("services")?,
            ingresses: read("ingresses")?,
        };
        Ok(LocalReport::of(status, assemble::apps(&responses)))
    }

    /// Read the inventory and deliver exactly one completed report or a stable error code.
    ///
    /// # Errors
    /// Returns the same error as [`Self::inventory`].
    pub fn inventory_with_events(
        &self,
        events: &mut impl ix_lifecycle::EventSink<crate::ClusterEvent>,
    ) -> Result<LocalReport, Error> {
        let result = self.inventory();
        events.emit(crate::ClusterEvent::Finished(
            crate::ClusterCompletion::Inventory(result.as_ref().cloned().map_err(Error::code)),
        ));
        result
    }
}
