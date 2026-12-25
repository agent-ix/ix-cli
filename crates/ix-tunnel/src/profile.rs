// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Admissions from the operator's routing profile and the local chart store (FR-183).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use ix_cluster::ClusterIdentity;
use ix_config::OwnerFile;
use ix_deploy::{ReleaseName, chart_label};
use ix_discovery::{
    AuthorizedCharts, ChartPackages, ChartPin, DeployableRole, DiscoveryError, DiscoveryErrorCode,
    Ghcr, GhcrOrganization, Namespace, PublicChartSource, RegistryCredential,
    RegistryCredentialLookup,
};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::Deserialize;

use crate::connector::{ChartOrigin, ConnectorChart, RELEASE};
use crate::{
    AdmittedChart, Authority, Error, ErrorCode, Hostname, InstalledRelease, Route,
    RoutingAdmission, SecretIdentity,
};

#[cfg(all(test, unix))]
#[path = "profile_tests.rs"]
mod tests;

const VERSION: u32 = 1;

/// Connector chart, edge statement and public routes that the operator approved.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoutingProfile {
    version: u32,
    connector: ChartPin,
    edge: EdgePolicy,
    routes: Vec<ApprovedRoute>,
}

/// What the operator states about the Cloudflare configuration, which IX cannot observe.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgePolicy {
    hosts: EdgeHosts,
    host_header: HostHeader,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum EdgeHosts {
    /// Only the listed hosts are published, without a wildcard.
    Exact,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum HostHeader {
    /// The incoming `Host` reaches the connector as it is.
    Unchanged,
}

/// One public host and the release entry that may serve it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedRoute {
    host: Hostname,
    /// kind cluster name, which survives a recreated cluster.
    cluster: String,
    namespace: Namespace,
    release: ReleaseName,
    #[serde(default)]
    entry: Option<String>,
}

impl ApprovedRoute {
    fn admits(&self, route: &Route) -> bool {
        self.host == route.host
            && self.cluster == route.key.cluster.name()
            && self.namespace == route.key.namespace
            && self.release == route.key.name
            && self.entry == route.entry
    }
}

impl RoutingProfile {
    #[implements("FR-183-AC-1")]
    fn decode(bytes: &[u8]) -> Option<Self> {
        let profile: Self = yaml_serde::from_slice(bytes).ok()?;
        // Irrefutable while both statements have one value, so a new value must be handled here.
        let EdgePolicy {
            hosts: EdgeHosts::Exact,
            host_header: HostHeader::Unchanged,
        } = profile.edge;
        let hosts: BTreeSet<_> = profile.routes.iter().map(|route| &route.host).collect();
        (profile.version == VERSION
            && profile.connector.repository.name() == RELEASE
            && !profile.routes.is_empty()
            && hosts.len() == profile.routes.len())
        .then_some(profile)
    }
}

/// The registry credential that the caller resolved for one connector download.
struct RegistryToken<'a>(&'a SecretValue);

impl RegistryCredentialLookup for RegistryToken<'_> {
    fn registry_credential(
        &self,
        _: &GhcrOrganization,
    ) -> Result<RegistryCredential, DiscoveryError> {
        RegistryCredential::try_new(self.0.expose_secret().to_owned())
    }
}

/// Authority of the distribution, which holds no approval of its own.
///
/// Every admission reads the profile again, so that a changed file takes effect at once.
pub struct ProfileAuthority {
    path: PathBuf,
    packages: ChartPackages,
}

impl ProfileAuthority {
    /// Select the profile of an IX user root and a chart store. Nothing is read or created.
    #[must_use]
    pub fn new(user_root: &Path, packages: ChartPackages) -> Self {
        Self {
            path: user_root.join("tunnel").join("routing-profile.yaml"),
            packages,
        }
    }

    fn refusal(&self, reason: &str) -> Error {
        Error::new(
            ErrorCode::Unadmitted,
            format!("The routing profile {} {reason}", self.path.display()),
        )
    }

    /// The current profile with the revision of its exact bytes.
    #[implements("FR-183-AC-1", "FR-123-AC-4")]
    fn profile(&self) -> Result<(RoutingProfile, String), Error> {
        let bytes = OwnerFile::new(self.path.clone())
            .read()
            .map_err(|error| Error::new(ErrorCode::Unadmitted, error.to_string()))?
            .ok_or_else(|| {
                self.refusal(
                    "does not exist, so IX starts no tunnel and publishes no host. The operator \
                     approves the connector chart and each public host there.",
                )
            })?;
        let profile = RoutingProfile::decode(&bytes)
            .ok_or_else(|| self.refusal("is malformed or from an unsupported version."))?;
        Ok((profile, hex::encode(digest(&SHA256, &bytes))))
    }

    /// The pinned connector package, read from the store or from `source`.
    #[implements("FR-183-AC-2")]
    fn connector_package(
        &self,
        source: Option<&dyn PublicChartSource>,
        pin: &ChartPin,
    ) -> Result<PathBuf, Error> {
        let stored = self
            .packages
            .package(source, pin.clone())
            .map_err(|error| unavailable(&error))?;
        verified(&stored.package, &pinned_label(pin))
    }
}

fn pinned_label(pin: &ChartPin) -> String {
    format!("{}-{}", pin.repository.name(), pin.version)
}

/// Require that the archive declares the expected chart name and version itself.
fn verified(package: &Path, chart: &str) -> Result<PathBuf, Error> {
    if chart_label(package).is_ok_and(|label| label == chart) {
        Ok(package.to_owned())
    } else {
        Err(Error::new(
            ErrorCode::Unadmitted,
            format!("The verified package does not hold the chart {chart}."),
        ))
    }
}

fn unavailable(error: &DiscoveryError) -> Error {
    let code = match error.code() {
        DiscoveryErrorCode::CredentialUnavailable => ErrorCode::Credential,
        DiscoveryErrorCode::Authentication
        | DiscoveryErrorCode::FetchFailed
        | DiscoveryErrorCode::DiscoveryLimit => ErrorCode::Provider,
        DiscoveryErrorCode::CacheWrite => ErrorCode::State,
        _ => ErrorCode::Unadmitted,
    };
    Error::new(
        code,
        format!("No verified chart package is available: {error}."),
    )
}

impl Authority for ProfileAuthority {
    #[implements("FR-183-AC-2", "FR-123-AC-4")]
    fn connector_chart(&self) -> Result<ConnectorChart, Error> {
        let pin = self.profile()?.0.connector;
        let origin = match self.packages.package(None, pin.clone()) {
            Ok(stored) => ChartOrigin::Local(verified(&stored.package, &pinned_label(&pin))?),
            Err(error)
                if matches!(
                    error.code(),
                    DiscoveryErrorCode::OfflineCacheMiss | DiscoveryErrorCode::InvalidCache
                ) =>
            {
                ChartOrigin::Registry
            }
            Err(error) => return Err(unavailable(&error)),
        };
        Ok(ConnectorChart {
            chart: pinned_label(&pin),
            origin,
            secret_name_value: "tunnelTokenSecret.name".to_owned(),
            secret_key_value: "tunnelTokenSecret.key".to_owned(),
            hosts_value: "routing.hosts".to_owned(),
        })
    }

    #[implements("FR-183-AC-5")]
    fn connector_hosts(&self, cluster: &ClusterIdentity) -> Result<Vec<Hostname>, Error> {
        let hosts: BTreeSet<_> = self
            .profile()?
            .0
            .routes
            .into_iter()
            .filter(|route| route.cluster == cluster.name())
            .map(|route| route.host)
            .collect();
        if hosts.is_empty() {
            return Err(self.refusal("approves no public host for the selected cluster."));
        }
        Ok(hosts.into_iter().collect())
    }

    #[implements("FR-183-AC-2")]
    fn fetch_connector_chart(
        &self,
        chart: &ConnectorChart,
        registry: &SecretValue,
    ) -> Result<PathBuf, Error> {
        let pin = self.profile()?.0.connector;
        if pinned_label(&pin) != chart.chart {
            return Err(self.refusal("changed while the connector was prepared."));
        }
        let token = RegistryToken(registry);
        let source = AuthorizedCharts::new(Ghcr::new(&token).map_err(|error| unavailable(&error))?);
        self.connector_package(Some(&source), &pin)
    }

    #[implements("FR-183-AC-4")]
    fn installed_chart(&self, release: &InstalledRelease) -> Result<AdmittedChart, Error> {
        let refused = |reason: &str| {
            Error::new(
                ErrorCode::Unadmitted,
                format!("The installed chart {} {reason}", release.chart),
            )
        };
        let mut found = self
            .packages
            .named(&release.chart)
            .map_err(|error| unavailable(&error))?
            .into_iter();
        let stored = match (found.next(), found.next()) {
            (Some(stored), None) => stored,
            (None, _) => {
                return Err(refused(
                    "has no verified package, so IX does not change its routing. Deploy the \
                     release from its published chart with `ix local up` first.",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(refused(
                    "matches several published packages with different contents.",
                ));
            }
        };
        let path = verified(&stored.package, &release.chart)?;
        let entry = match stored.metadata.role {
            DeployableRole::Service => None,
            DeployableRole::App => Some(
                stored
                    .metadata
                    .entry
                    .filter(|entry| !entry.is_empty())
                    .ok_or_else(|| refused("declares no entry that a public host can reach."))?,
            ),
        };
        Ok(AdmittedChart {
            path,
            chart: release.chart.clone(),
            entry,
        })
    }

    #[implements("FR-183-AC-3")]
    fn admit_route(&self, route: &Route) -> Result<RoutingAdmission, Error> {
        let (profile, profile_revision) = self.profile()?;
        if profile.routes.iter().any(|approved| approved.admits(route)) {
            Ok(RoutingAdmission {
                profile_revision,
                route: route.clone(),
            })
        } else {
            Err(self.refusal(&format!(
                "does not approve {} for {}/{} on cluster {}.",
                route.host,
                route.key.namespace,
                route.key.name.as_str(),
                route.key.cluster.name()
            )))
        }
    }

    fn exclude_consumers(
        &self,
        _secret: &SecretIdentity,
        _work: &mut dyn FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        Err(Error::new(
            ErrorCode::Unadmitted,
            "Kubernetes cannot keep new consumers from referencing the credential Secret.",
        ))
    }
}
