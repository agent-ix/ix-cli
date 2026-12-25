// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exact release identity on one cluster instance (FR-126).

use ix_cluster::ClusterIdentity;
use ix_deploy::ReleaseName;
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::Error;

/// One Helm release on one verified cluster instance.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseKey {
    /// Verified cluster instance.
    pub cluster: ClusterIdentity,
    /// Exact Kubernetes namespace.
    pub namespace: Namespace,
    /// Exact Helm release name.
    pub name: ReleaseName,
}

impl ReleaseKey {
    /// Whether `earlier` names the same release on an instance that this cluster replaced.
    #[implements("FR-126-AC-4")]
    pub(crate) fn supersedes(&self, earlier: &Self) -> bool {
        self.cluster.replaces(&earlier.cluster)
            && self.namespace == earlier.namespace
            && self.name == earlier.name
    }
}

/// Operator selection that binds a name-only legacy entry to one target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LegacyScope {
    /// kind cluster name that the operator selected.
    pub cluster: String,
    /// Namespace that the operator selected.
    pub namespace: Namespace,
}

impl LegacyScope {
    /// Parse the `<cluster>/<namespace>` form.
    ///
    /// # Errors
    /// Returns invalid unless both parts are present and well formed.
    pub fn parse(text: &str) -> Result<Self, Error> {
        text.split_once('/')
            .filter(|(cluster, _)| !cluster.is_empty())
            .and_then(|(cluster, namespace)| {
                Some(Self {
                    cluster: cluster.to_owned(),
                    namespace: Namespace::try_new(namespace).ok()?,
                })
            })
            .ok_or_else(|| Error::invalid("Provide the legacy scope as <cluster>/<namespace>."))
    }
}

/// A failed upgrade that is newer than the revision Helm reuses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailedRevision {
    /// Failed revision.
    pub revision: u64,
    /// Chart of the failed revision in Helm's `<name>-<version>` form.
    pub chart: String,
}

/// A release that Helm reports as present, at the revision whose values an upgrade reuses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledRelease {
    /// Exact release name.
    pub name: ReleaseName,
    /// Namespace of the release storage.
    pub namespace: Namespace,
    /// Installed chart in Helm's `<name>-<version>` form.
    pub chart: String,
    /// Current revision.
    pub revision: u64,
    /// Helm's status text, such as `deployed`.
    pub status: String,
    /// The newest revision, when it failed on top of the described one.
    pub failed: Option<FailedRevision>,
}

impl InstalledRelease {
    /// Same release for the given key.
    pub(crate) fn is(&self, key: &ReleaseKey) -> bool {
        self.name == key.name && self.namespace == key.namespace
    }

    /// Whether Helm finished the described revision.
    #[must_use]
    pub fn is_deployed(&self) -> bool {
        self.status == "deployed"
    }
}
