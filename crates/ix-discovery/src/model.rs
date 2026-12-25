// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Validated provider identities and normalized deployment metadata (FR-091 and FR-092).

use std::fmt;

use ix_marketplace::{
    ArtifactDigest, ArtifactIdentity, CatalogSourceId, ContributionKind, ContributionOffer,
    ContributionRef, ContributionSearchReport, InstallScope,
};
use ix_trace_rs::implements;
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::invalid;
use crate::{DiscoveryError, DiscoveryErrorCode};

macro_rules! identifier {
    ($(#[$doc:meta])* $name:ident, $rule:expr, $message:literal) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            /// Validates and stores the identity.
            ///
            /// # Errors
            /// Returns an invalid metadata diagnostic when the identity is malformed.
            pub fn try_new(value: &str) -> Result<Self, DiscoveryError> {
                Self::try_from(value.to_owned())
            }

            /// Returns the validated identity spelling.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = DiscoveryError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                if ($rule)(&value) {
                    Ok(Self(value))
                } else {
                    Err(invalid($message))
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }
    };
}

fn dns_label(value: &str, limit: usize) -> bool {
    let alphanumeric = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    value.len() <= limit
        && value.as_bytes().first().is_some_and(alphanumeric)
        && value.as_bytes().last().is_some_and(alphanumeric)
        && value
            .as_bytes()
            .iter()
            .all(|byte| alphanumeric(byte) || *byte == b'-')
}

fn repository(value: &str) -> bool {
    let alphanumeric = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    value.len() <= 255
        && value.contains('/')
        && value.split('/').all(|segment| {
            segment.as_bytes().first().is_some_and(alphanumeric)
                && segment.as_bytes().last().is_some_and(alphanumeric)
                && segment
                    .as_bytes()
                    .iter()
                    .all(|byte| alphanumeric(byte) || matches!(byte, b'_' | b'.' | b'-'))
        })
}

fn registry_tag(value: &str) -> bool {
    value.len() <= 128
        && value
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

identifier!(
    /// GitHub organization in canonical lowercase spelling.
    GhcrOrganization, |value: &str| dns_label(value, 39) && !value.contains("--"),
    "invalid GHCR organization"
);
identifier!(
    /// Nested GHCR package path within an organization.
    ChartRepository, repository, "invalid GHCR chart repository"
);
identifier!(
    /// Original registry tag spelling.
    ChartTag, registry_tag, "invalid chart tag"
);
identifier!(
    /// Kubernetes namespace DNS label.
    Namespace, |value: &str| dns_label(value, 63), "invalid deployment namespace"
);

impl Namespace {
    /// Resolves a chart annotation, defaulting absent or blank data to `apps`.
    ///
    /// # Errors
    /// Returns invalid metadata for a malformed nonempty annotation.
    pub fn from_annotation(value: Option<&str>) -> Result<Self, DiscoveryError> {
        match value.map(str::trim).filter(|value| !value.is_empty()) {
            Some(value) => Self::try_new(value),
            None => Ok(Self::default()),
        }
    }
}

impl Default for Namespace {
    fn default() -> Self {
        Self("apps".to_owned())
    }
}

impl ChartRepository {
    /// Returns the chart name, the last component of the validated path.
    #[must_use]
    pub fn name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }
}

/// Deployment role from an admitted input or a recognized chart annotation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployableRole {
    /// Umbrella chart or server.
    App,
    /// Standalone service.
    Service,
}

/// Common metadata used by downstream deployment selection and planning.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentMetadata {
    /// Deployment role.
    pub role: DeployableRole,
    /// Declared namespace with the fallback already applied.
    pub namespace: Namespace,
    /// Optional display title.
    pub title: Option<String>,
    /// Optional discovery category.
    pub category: Option<String>,
    /// Tags in declaration order.
    pub tags: Vec<String>,
    /// Optional publisher-declared source locator, for display.
    pub source: Option<String>,
    /// App's primary chart dependency, where declared.
    pub entry: Option<String>,
}

/// Exact locator and version selected for one chart, independent of artifact verification.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChartPin {
    /// Organization that owns the OCI repository.
    pub organization: GhcrOrganization,
    /// Full nested package path beneath the organization.
    pub repository: ChartRepository,
    /// Selected tag.
    pub version: ChartTag,
    /// Resolved OCI manifest digest.
    pub digest: ArtifactDigest,
}

/// Normalized OCI chart information.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Chart {
    /// Immutable registry selection.
    pub pin: ChartPin,
    /// Shared deployment metadata.
    pub metadata: DeploymentMetadata,
}

/// Fully qualified deployable provider, independent of version and installation state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderIdentity {
    /// Chart identity includes the full GHCR repository path.
    Ghcr {
        /// Organization that owns the repository.
        organization: GhcrOrganization,
        /// Nested path under the organization.
        repository: ChartRepository,
    },
    /// Server identity includes the catalog source and named contribution.
    Marketplace {
        /// Operator-configured catalog source.
        source: CatalogSourceId,
        /// Named server contribution and owning module.
        contribution: ContributionRef,
    },
}

impl fmt::Display for ProviderIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ghcr {
                organization,
                repository,
            } => {
                write!(formatter, "oci://ghcr.io/{organization}/{repository}")
            }
            Self::Marketplace {
                source,
                contribution,
            } => {
                write!(
                    formatter,
                    "marketplace:{source}/{}/{}",
                    contribution.module, contribution.key.name
                )
            }
        }
    }
}

impl From<&ChartPin> for ProviderIdentity {
    fn from(chart: &ChartPin) -> Self {
        Self::Ghcr {
            organization: chart.organization.clone(),
            repository: chart.repository.clone(),
        }
    }
}

impl From<&ContributionOffer> for ProviderIdentity {
    fn from(offer: &ContributionOffer) -> Self {
        Self::Marketplace {
            source: offer.source.clone(),
            contribution: offer.contribution.clone(),
        }
    }
}

/// Provider-specific origin carried into planning.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeployableOrigin {
    /// Exact OCI chart metadata from the GHCR discovery provider.
    Ghcr(ChartPin),
    /// Exact artifact and contribution in one marketplace installation scope.
    Marketplace {
        /// Artifact provided by the active server handoff.
        artifact: ArtifactIdentity,
        /// Named contribution from that artifact.
        contribution: ContributionRef,
        /// Installed scope of the active server.
        scope: InstallScope,
    },
}

impl DeployableOrigin {
    /// Returns the source-qualified identity.
    #[must_use]
    pub fn provider(&self) -> ProviderIdentity {
        match self {
            Self::Ghcr(chart) => chart.into(),
            Self::Marketplace {
                artifact,
                contribution,
                ..
            } => ProviderIdentity::Marketplace {
                source: artifact.source.clone(),
                contribution: contribution.clone(),
            },
        }
    }

    /// Returns the unqualified chart or named server contribution.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Ghcr(chart) => chart.repository.name(),
            Self::Marketplace { contribution, .. } => contribution.key.name.as_str(),
        }
    }
}

/// Common discovery model. Marketplace operation authority is conveyed separately by its lease.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Deployable {
    /// Exact provider and deployment origin.
    pub origin: DeployableOrigin,
    /// Normalized role, namespace and descriptive fields.
    pub metadata: DeploymentMetadata,
}

impl From<Chart> for Deployable {
    fn from(chart: Chart) -> Self {
        Self {
            origin: DeployableOrigin::Ghcr(chart.pin),
            metadata: chart.metadata,
        }
    }
}

/// Short name, qualified provider identity or exact marketplace release.
#[derive(Clone, Copy, Debug)]
pub enum DeployableSelector<'a> {
    /// Short name that must resolve to exactly one entry.
    Name(&'a str),
    /// Select the exact repository or marketplace source and contribution.
    Provider(&'a ProviderIdentity),
    /// Select a particular marketplace release from a qualified provider.
    MarketplaceRelease {
        /// Operator-configured catalog source.
        source: &'a CatalogSourceId,
        /// Named server and its qualified owning module.
        contribution: &'a ContributionRef,
        /// Exact advertised version including build metadata.
        version: &'a Version,
    },
}

/// A chart or marketplace offer selected from metadata before any operation starts.
#[derive(Clone, Copy, Debug)]
pub enum DiscoveredDeployable<'a> {
    /// A chart with an exact recorded OCI revision.
    Chart(&'a Chart),
    /// An advertised server that requires an explicit activation handoff for use.
    Server(&'a ContributionOffer),
}

impl DiscoveredDeployable<'_> {
    /// Returns the source-qualified identity.
    #[must_use]
    pub fn provider(self) -> ProviderIdentity {
        match self {
            Self::Chart(chart) => (&chart.pin).into(),
            Self::Server(offer) => offer.into(),
        }
    }

    fn matches(self, selector: DeployableSelector<'_>) -> bool {
        match selector {
            DeployableSelector::Name(name) => match self {
                Self::Chart(chart) => chart.pin.repository.name() == name,
                Self::Server(offer) => offer.contribution.key.name.as_str() == name,
            },
            DeployableSelector::Provider(identity) => self.provider() == *identity,
            DeployableSelector::MarketplaceRelease {
                source,
                contribution,
                version,
            } => {
                matches!(self, Self::Server(offer)
                    if offer.source == *source
                        && offer.contribution == *contribution
                        && offer.version == *version)
            }
        }
    }
}

/// Selects one chart or server offer from metadata without using activation or deployment.
///
/// # Errors
/// Returns an invalid-metadata error if the report is not from a server search, an
/// incomplete-catalog error if a filtered or unavailable catalog prevents selection, or an
/// ambiguous or missing error unless exactly one deployable matches.
#[implements("FR-092-AC-3")]
pub fn select_discovered<'a>(
    charts: &'a [Chart],
    servers: &'a ContributionSearchReport,
    selector: DeployableSelector<'_>,
) -> Result<DiscoveredDeployable<'a>, DiscoveryError> {
    if servers.kind() != ContributionKind::Server {
        return Err(DiscoveryError::new(
            DiscoveryErrorCode::InvalidMetadata,
            "the marketplace report does not list servers",
        ));
    }
    let covered = match selector {
        DeployableSelector::Name(_) => servers.covers(None),
        DeployableSelector::MarketplaceRelease { source, .. }
        | DeployableSelector::Provider(ProviderIdentity::Marketplace { source, .. }) => {
            servers.covers(Some(source))
        }
        DeployableSelector::Provider(ProviderIdentity::Ghcr { .. }) => true,
    };
    if !covered {
        return Err(DiscoveryError::new(
            DiscoveryErrorCode::IncompleteCatalog,
            "catalog metadata does not cover the requested selection",
        ));
    }
    let mut matches = charts
        .iter()
        .map(DiscoveredDeployable::Chart)
        .chain(servers.offers().iter().map(DiscoveredDeployable::Server))
        .filter(|candidate| candidate.matches(selector));
    let first = matches.next().ok_or_else(|| {
        DiscoveryError::new(DiscoveryErrorCode::Missing, "deployable was not discovered")
    })?;
    if matches.next().is_some() {
        return Err(DiscoveryError::new(
            DiscoveryErrorCode::Ambiguous,
            "deployable selection matches multiple providers or versions",
        ));
    }
    Ok(first)
}
