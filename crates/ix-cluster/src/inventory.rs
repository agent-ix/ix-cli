// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The report of what runs in a local cluster, and its read-only observation (FR-190).
//!
//! These types are the one contract of the report: the reader builds them, the host writes
//! them, and `docs/schemas/local-report.schema.json` publishes them.

mod assemble;

use std::ffi::OsString;

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::cluster::{PROVIDER_LIMIT, argv};
use crate::{Cluster, Context, Error, ErrorCode, Executor};

/// Version of the report contract.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// Why a part of the report could not be read.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadableReason {
    /// The selected cluster does not exist.
    ClusterAbsent,
    /// The provider or the Kubernetes API could not be reached or verified.
    ClusterUnreachable,
    /// The read request failed.
    QueryFailed,
    /// The response could not be decoded.
    Malformed,
    /// The observed objects do not state the value.
    NotReported,
    /// The observed objects state more than one value.
    Ambiguous,
}

/// A value that was read, or the reason that it was not.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Observed<T> {
    /// The observation succeeded.
    Read {
        /// Observed value.
        value: T,
    },
    /// The observation did not succeed.
    Unreadable {
        /// Stable failure category.
        reason: UnreadableReason,
    },
}

impl<T> Observed<T> {
    const fn is_read(&self) -> bool {
        matches!(self, Self::Read { .. })
    }
}

/// Whether the selected cluster could be observed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterState {
    /// The cluster exists and its context was verified.
    Reachable,
    /// No cluster of that name exists.
    Absent,
    /// The cluster could not be reached or verified.
    Unreachable,
}

/// The selected cluster.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterReport {
    /// Kind cluster name.
    pub name: String,
    /// Observation state.
    pub state: ClusterState,
}

/// Aggregate workload health of one app.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppHealth {
    /// Every wanted replica is ready.
    Healthy,
    /// A wanted replica is not ready.
    Degraded,
    /// No replica is wanted.
    Stopped,
    /// A workload did not state its status.
    Unknown,
}

/// One container image of an app.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// Image reference of the workload template.
    pub reference: String,
    /// Digest that the running pods report.
    pub digest: ImageDigest,
}

/// The digest of an image.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImageDigest {
    /// The pods report one digest.
    Read {
        /// `sha256:` digest.
        value: String,
    },
    /// No single digest was observed.
    Unreadable {
        /// Stable failure category.
        reason: UnreadableReason,
    },
}

/// One storage claim that an app mounts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    /// PersistentVolumeClaim name.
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
    /// Chart version.
    pub version: Observed<String>,
    /// Container images.
    pub images: Vec<Image>,
    /// Workload health.
    pub health: AppHealth,
    /// Mounted storage claims.
    pub volumes: Observed<Vec<Volume>>,
    /// Ingress hosts and Service ports.
    pub addresses: Observed<Vec<Address>>,
}

/// The whole report.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalReport {
    /// Contract version.
    pub schema_version: u32,
    /// Selected cluster.
    pub cluster: ClusterReport,
    /// Running apps.
    pub apps: Observed<Vec<App>>,
}

impl LocalReport {
    /// Report a cluster from which no app could be read.
    #[must_use]
    #[implements("FR-190-AC-3")]
    pub fn unobserved(name: impl Into<String>, state: ClusterState) -> Self {
        let reason = match state {
            ClusterState::Absent => UnreadableReason::ClusterAbsent,
            ClusterState::Reachable | ClusterState::Unreachable => {
                UnreadableReason::ClusterUnreachable
            }
        };
        Self {
            schema_version: REPORT_SCHEMA_VERSION,
            cluster: ClusterReport {
                name: name.into(),
                state,
            },
            apps: Observed::Unreadable { reason },
        }
    }

    /// Whether every part of the report was read.
    #[must_use]
    pub fn complete(&self) -> bool {
        let Observed::Read { value } = &self.apps else {
            return false;
        };
        value.iter().all(|app| {
            app.version.is_read()
                && app.health != AppHealth::Unknown
                && app
                    .images
                    .iter()
                    .all(|image| matches!(image.digest, ImageDigest::Read { .. }))
                && app.addresses.is_read()
                && match &app.volumes {
                    Observed::Read { value } => value
                        .iter()
                        .all(|volume| volume.phase.is_read() && volume.capacity.is_read()),
                    Observed::Unreadable { .. } => false,
                }
        })
    }
}

impl<E: Executor> Cluster<'_, E> {
    /// Observe the running apps. A failed read is part of the report, not an error.
    ///
    /// # Errors
    /// Returns only an interruption.
    #[implements("FR-190-AC-2", "FR-190-AC-3", "FR-190-AC-4", "FR-190-AC-5")]
    pub fn inventory(&self) -> Result<LocalReport, Error> {
        let name = self.target().name();
        let context = match self.existing().and_then(|_| self.context()) {
            Ok(context) => context,
            Err(error) => {
                let state = match error.code() {
                    ErrorCode::Interrupted => return Err(error),
                    ErrorCode::Absent => ClusterState::Absent,
                    _ => ClusterState::Unreachable,
                };
                return Ok(LocalReport::unobserved(name, state));
            }
        };
        let responses = assemble::Responses {
            workloads: self.observe_kind(&context, "deployments,statefulsets,daemonsets")?,
            pods: self.observe_kind(&context, "pods")?,
            claims: self.observe_kind(&context, "persistentvolumeclaims")?,
            services: self.observe_kind(&context, "services")?,
            ingresses: self.observe_kind(&context, "ingresses")?,
        };
        Ok(LocalReport {
            schema_version: REPORT_SCHEMA_VERSION,
            cluster: ClusterReport {
                name: name.to_owned(),
                state: ClusterState::Reachable,
            },
            apps: assemble::apps(&responses),
        })
    }

    fn observe_kind(
        &self,
        context: &Context,
        kind: &str,
    ) -> Result<Result<Vec<u8>, UnreadableReason>, Error> {
        let mut args = argv(["get"]);
        args.push(OsString::from(kind));
        args.extend(argv(["-A", "-o", "json"]));
        match self.kube(context, &args, &[], PROVIDER_LIMIT) {
            Ok(bytes) => Ok(Ok(bytes)),
            Err(error) if error.code() == ErrorCode::Interrupted => Err(error),
            Err(_) => Ok(Err(UnreadableReason::QueryFailed)),
        }
    }
}
