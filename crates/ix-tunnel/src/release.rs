// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exact release identity on one cluster instance (FR-126).

use ix_cluster::ClusterIdentity;
use ix_discovery::Namespace;
use serde::{Deserialize, Serialize};

use crate::Error;

/// A Helm release name within Helm's length limit.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct ReleaseName(String);

impl ReleaseName {
    /// Validate a release name for exact Helm selection.
    ///
    /// # Errors
    /// Returns invalid for a name outside Helm's DNS label grammar.
    pub fn try_new(name: &str) -> Result<Self, Error> {
        Self::try_from(name.to_owned())
    }

    /// The validated name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReleaseName {
    type Error = Error;

    fn try_from(name: String) -> Result<Self, Error> {
        if name.len() > 53 || Namespace::try_new(&name).is_err() {
            return Err(Error::invalid("Invalid Helm release name."));
        }
        Ok(Self(name))
    }
}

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

/// A release that Helm reports as present.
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
}

impl InstalledRelease {
    /// Whether Helm finished the current revision.
    #[must_use]
    pub fn is_deployed(&self) -> bool {
        self.status == "deployed"
    }
}
