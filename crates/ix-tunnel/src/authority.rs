// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Admissions that a tunnel change needs from outside Helm and Kubernetes (FR-123, FR-127).

use std::path::PathBuf;

use ix_cluster::ClusterIdentity;
use ix_secrets::SecretValue;

use crate::connector::ConnectorChart;
use crate::{Error, Hostname, InstalledRelease, ReleaseKey, SecretIdentity};

/// The exact route for which admission is requested.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Route {
    /// Release that serves the host.
    pub key: ReleaseKey,
    /// Umbrella entry that serves the host, or `None` for a single service.
    pub entry: Option<String>,
    /// Exact public host name.
    pub host: Hostname,
}

/// Permission of the current edge routing profile for one route.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoutingAdmission {
    /// Revision of the profile that granted the route.
    pub profile_revision: String,
    /// The granted route.
    pub route: Route,
}

/// The verified chart of an installed release.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmittedChart {
    /// Local path of the exact installed chart version with its dependencies.
    pub path: PathBuf,
    /// Chart in Helm's `<name>-<version>` form.
    pub chart: String,
    /// Declared entry subchart of an umbrella, or `None` for a single service.
    pub entry: Option<String>,
}

/// Verified chart, routing and credential-consumer evidence for the selected cluster.
pub trait Authority {
    /// Admit the connector chart and its routing profile.
    ///
    /// # Errors
    /// Refuses when no verified chart accepts a credential Secret reference.
    fn connector_chart(&self) -> Result<ConnectorChart, Error>;

    /// Public hosts that the connector of one cluster may forward, in a stable order.
    ///
    /// # Errors
    /// Refuses a missing profile and a cluster without an approved host.
    fn connector_hosts(&self, cluster: &ClusterIdentity) -> Result<Vec<Hostname>, Error>;

    /// Fetch and verify the files of an admitted registry chart, and return their local path.
    ///
    /// # Errors
    /// Refuses a denied download and files that differ from the admitted chart.
    fn fetch_connector_chart(
        &self,
        chart: &ConnectorChart,
        registry: &SecretValue,
    ) -> Result<PathBuf, Error>;

    /// Admit the exact chart version of an installed release, with its declared entry.
    ///
    /// # Errors
    /// Refuses when the installed chart or its entry metadata cannot be verified.
    fn installed_chart(&self, release: &InstalledRelease) -> Result<AdmittedChart, Error>;

    /// Admit one route under the current routing profile.
    ///
    /// # Errors
    /// Refuses a missing or revoked profile and a route outside it.
    fn admit_route(&self, route: &Route) -> Result<RoutingAdmission, Error>;

    /// Run `work` while the provider keeps new consumers from referencing the Secret.
    ///
    /// # Errors
    /// Refuses without running `work` when the provider cannot enforce the exclusion, and
    /// otherwise returns the result of `work`.
    fn exclude_consumers(
        &self,
        secret: &SecretIdentity,
        work: &mut dyn FnMut() -> Result<(), Error>,
    ) -> Result<(), Error>;
}
