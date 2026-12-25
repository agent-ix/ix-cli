// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bounded GitHub Packages and GHCR discovery (FR-091).

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ix_marketplace::ArtifactDigest;
use ix_trace_rs::implements;
use semver::Version;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use ureq::http::HeaderValue;
use ureq::tls::TlsConfig;
use url::Url;
use zeroize::Zeroizing;

use crate::error::invalid;
use crate::{
    Chart, ChartPin, ChartRepository, ChartTag, DeployableRole, DeploymentMetadata, DiscoveryError,
    DiscoveryErrorCode, GhcrOrganization, Namespace,
};

const MANIFESTS: &str = concat!(
    "application/vnd.oci.image.manifest.v1+json, ",
    "application/vnd.oci.image.index.v1+json, ",
    "application/vnd.docker.distribution.manifest.v2+json, ",
    "application/vnd.docker.distribution.manifest.list.v2+json",
);
const HELM_CONFIG: &str = "application/vnd.cncf.helm.config.v1+json";
const HELM_CHART_LAYER: &str = "application/vnd.cncf.helm.chart.content.v1.tar+gzip";
const GH_API: &str = "application/vnd.github+json";
const MAX_CREDENTIAL_BYTES: usize = 4_096;
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PAGES: u8 = 10;

/// Source of chart metadata for one organization.
pub trait ChartSource {
    /// Acquires a complete snapshot for the selected organization.
    ///
    /// # Errors
    /// Returns a discovery diagnostic when a complete snapshot is unavailable.
    fn discover(&self, organization: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError>;
}

/// A host-supplied registry credential with no display or wire representation.
pub struct RegistryCredential(Zeroizing<String>);

impl RegistryCredential {
    /// Wraps a token obtained from the host's authorized registry credential store.
    ///
    /// # Errors
    /// Returns a credential diagnostic for an empty, malformed or oversized token.
    pub fn try_new(value: String) -> Result<Self, DiscoveryError> {
        let value = Zeroizing::new(value);
        if value.is_empty()
            || value.len() > MAX_CREDENTIAL_BYTES
            || !value.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(credential_unavailable());
        }
        Ok(Self(value))
    }
}

/// Lazy lookup of the built-in GitHub registry credential.
pub trait RegistryCredentialLookup {
    /// Returns the credential authorized by the host for this selected organization.
    ///
    /// # Errors
    /// Returns a typed diagnostic when the credential is unavailable or refused.
    fn registry_credential(
        &self,
        organization: &GhcrOrganization,
    ) -> Result<RegistryCredential, DiscoveryError>;
}

/// Native, redirect-free HTTPS adapter for the fixed GitHub Packages and GHCR origins.
pub struct Ghcr<'a> {
    agent: ureq::Agent,
    lookup: &'a dyn RegistryCredentialLookup,
    github: Url,
    registry: Url,
}

impl<'a> Ghcr<'a> {
    /// Creates a registry adapter. Constructing the adapter opens no credential or connection.
    ///
    /// # Errors
    /// Returns a diagnostic if the built-in HTTPS endpoints cannot be parsed.
    pub fn new(lookup: &'a dyn RegistryCredentialLookup) -> Result<Self, DiscoveryError> {
        Self::with_endpoints(
            lookup,
            TlsConfig::default(),
            "https://api.github.com/",
            "https://ghcr.io/",
        )
    }

    fn with_endpoints(
        lookup: &'a dyn RegistryCredentialLookup,
        tls: TlsConfig,
        github: &str,
        registry: &str,
    ) -> Result<Self, DiscoveryError> {
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(true)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build();
        Ok(Self {
            agent: config.into(),
            lookup,
            github: Url::parse(github).map_err(|_| fetch_failed())?,
            registry: Url::parse(registry).map_err(|_| fetch_failed())?,
        })
    }
}

impl ChartSource for Ghcr<'_> {
    #[implements("FR-091-AC-1", "FR-091-AC-2")]
    fn discover(&self, organization: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        let credential = self.lookup.registry_credential(organization)?;
        let github = authorization("Bearer", &credential.0)?;
        let credentials = Zeroizing::new(format!("x:{}", *credential.0));
        let registry = Zeroizing::new(STANDARD.encode(credentials.as_bytes()));
        let registry = authorization("Basic", &registry)?;
        let start = Instant::now();

        let packages = self.pages::<Package>(
            &self.github,
            &["orgs", organization.as_str(), "packages"],
            &[("package_type", "container")],
            &github,
            start,
        )?;
        let mut repos = BTreeSet::new();
        for package in packages {
            if package.name.contains('/') {
                repos.insert(ChartRepository::try_from(package.name)?);
            }
        }

        let mut charts = Vec::new();
        for repository in repos {
            let versions = self.pages::<PackageVersion>(
                &self.github,
                &[
                    "orgs",
                    organization.as_str(),
                    "packages",
                    "container",
                    repository.as_str(),
                    "versions",
                ],
                &[],
                &github,
                start,
            )?;
            let Some((version, hash)) = latest_tag(versions)? else {
                continue;
            };
            let pin = ChartPin {
                organization: organization.clone(),
                repository,
                version,
                digest: hash,
            };
            let manifest = self.manifest(&pin, &registry, start)?;
            if let Some(metadata) = chart_metadata(manifest)? {
                charts.push(Chart { pin, metadata });
            }
        }
        Ok(charts)
    }
}

impl Ghcr<'_> {
    fn pages<T: DeserializeOwned>(
        &self,
        base: &Url,
        path: &[&str],
        query: &[(&str, &str)],
        credential: &HeaderValue,
        start: Instant,
    ) -> Result<Vec<T>, DiscoveryError> {
        let mut result = Vec::new();
        for page in 1..=MAX_PAGES {
            let mut url = endpoint(base, path)?;
            url.query_pairs_mut()
                .extend_pairs(query)
                .append_pair("per_page", "100")
                .append_pair("page", &page.to_string());
            let (bytes, next) = self.get(&url, GH_API, credential, start)?;
            let records: Vec<T> = decode(&bytes)?;
            if records.len() > 100 {
                return Err(discovery_limit());
            }
            result.extend(records);
            if !next {
                return Ok(result);
            }
        }
        Err(discovery_limit())
    }

    fn manifest(
        &self,
        chart: &ChartPin,
        credential: &HeaderValue,
        start: Instant,
    ) -> Result<Manifest, DiscoveryError> {
        let mut endpoint_token = endpoint(&self.registry, &["token"])?;
        endpoint_token
            .query_pairs_mut()
            .append_pair("service", "ghcr.io")
            .append_pair(
                "scope",
                &format!(
                    "repository:{}/{}:pull",
                    chart.organization, chart.repository
                ),
            );
        let (bytes, _) = self.get(&endpoint_token, "application/json", credential, start)?;
        let token: TokenResponse = decode(&Zeroizing::new(bytes))?;
        let token = RegistryCredential::try_new(token.token)?;
        let registry = authorization("Bearer", &token.0)?;
        let mut url = endpoint(&self.registry, &["v2", chart.organization.as_str()])?;
        url.path_segments_mut()
            .map_err(|()| fetch_failed())?
            .extend(chart.repository.as_str().split('/'))
            .extend(["manifests", chart.digest.as_str()]);
        let (bytes, _) = self.get(&url, MANIFESTS, &registry, start)?;
        let mut actual = String::from("sha256:");
        for byte in digest(&SHA256, &bytes).as_ref() {
            write!(actual, "{byte:02x}").map_err(|_| fetch_failed())?;
        }
        if chart.digest.as_str() != actual {
            return Err(invalid(
                "the OCI manifest does not match the selected digest",
            ));
        }
        decode(&bytes)
    }

    fn get(
        &self,
        url: &Url,
        accept: &str,
        credential: &HeaderValue,
        start: Instant,
    ) -> Result<(Vec<u8>, bool), DiscoveryError> {
        if start.elapsed() >= DISCOVERY_TIMEOUT {
            return Err(discovery_limit());
        }
        let response = self
            .agent
            .get(url.as_str())
            .header("authorization", credential.clone())
            .header("accept", accept)
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(401 | 403) => DiscoveryError::new(
                    DiscoveryErrorCode::Authentication,
                    "registry metadata access was refused",
                ),
                _ => fetch_failed(),
            })?;
        if !response.status().is_success() {
            return Err(fetch_failed());
        }
        let next = response.headers().get_all("link").iter().any(|link| {
            link.to_str().is_ok_and(|value| {
                value.split(',').any(|segment| {
                    segment
                        .split(';')
                        .skip(1)
                        .any(|parameter| parameter.trim() == "rel=\"next\"")
                })
            })
        });
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .map_err(|error| match error {
                ureq::Error::BodyExceedsLimit(_) => discovery_limit(),
                _ => fetch_failed(),
            })?;
        if start.elapsed() >= DISCOVERY_TIMEOUT {
            return Err(discovery_limit());
        }
        Ok((bytes, next))
    }
}

fn endpoint(base: &Url, path: &[&str]) -> Result<Url, DiscoveryError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|()| fetch_failed())?
        .pop_if_empty()
        .extend(path.iter().copied());
    Ok(url)
}

fn authorization(scheme: &str, token: &str) -> Result<HeaderValue, DiscoveryError> {
    let value = Zeroizing::new(format!("{scheme} {token}"));
    let mut header = HeaderValue::from_str(&value).map_err(|_| credential_unavailable())?;
    header.set_sensitive(true);
    Ok(header)
}

// GitHub and OCI define additional response members. Only these typed projections are consumed.
#[derive(Deserialize)]
struct Package {
    name: String,
}

#[derive(Deserialize)]
struct PackageVersion {
    name: String,
    metadata: Option<PackageMetadata>,
}

#[derive(Deserialize)]
struct PackageMetadata {
    container: Option<ContainerMetadata>,
}

#[derive(Deserialize)]
struct ContainerMetadata {
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u8,
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Vec<Descriptor>,
    #[serde(default)]
    annotations: Annotations,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    media_type: String,
}

#[derive(Default, Deserialize)]
struct Annotations {
    #[serde(rename = "org.agent-ix.deployable")]
    role: Option<String>,
    #[serde(rename = "org.agent-ix.namespace")]
    namespace: Option<String>,
    #[serde(rename = "org.agent-ix.title")]
    title: Option<String>,
    #[serde(rename = "org.agent-ix.category")]
    category: Option<String>,
    #[serde(rename = "org.agent-ix.tags")]
    tags: Option<String>,
    #[serde(rename = "org.opencontainers.image.source")]
    source: Option<String>,
    #[serde(rename = "org.agent-ix.entry")]
    entry: Option<String>,
}

fn latest_tag(
    versions: Vec<PackageVersion>,
) -> Result<Option<(ChartTag, ArtifactDigest)>, DiscoveryError> {
    let mut best: Option<(ChartTag, String, Option<Version>)> = None;
    for version in versions {
        let Some(container) = version.metadata.and_then(|metadata| metadata.container) else {
            continue;
        };
        for tag in container.tags {
            let tag = ChartTag::try_from(tag)?;
            let semver = helm_tag_version(&tag);
            let better = match (&semver, best.as_ref()) {
                (_, None) | (Some(_), Some((_, _, None))) => true,
                (Some(candidate), Some((_, _, Some(current)))) => {
                    candidate.cmp_precedence(current).is_gt()
                }
                _ => false,
            };
            if better {
                best = Some((tag, version.name.clone(), semver));
            }
        }
    }
    best.map(|(tag, hash, _)| {
        let hash =
            ArtifactDigest::try_from(hash).map_err(|_| invalid("invalid OCI manifest digest"))?;
        Ok((tag, hash))
    })
    .transpose()
}

fn helm_tag_version(tag: &ChartTag) -> Option<Version> {
    let version = tag.as_str().strip_prefix('v').unwrap_or(tag.as_str());
    match version.split_once('_') {
        Some((base, build)) => Version::parse(&format!("{base}+{build}")).ok(),
        None => Version::parse(version).ok(),
    }
}

fn chart_metadata(manifest: Manifest) -> Result<Option<DeploymentMetadata>, DiscoveryError> {
    if manifest.schema_version != 2 {
        return Err(invalid("unsupported OCI manifest version"));
    }
    if manifest
        .config
        .is_none_or(|config| config.media_type != HELM_CONFIG)
    {
        return Ok(None);
    }
    let annotations = manifest.annotations;
    let role = match annotations.role.as_deref() {
        Some("app") => DeployableRole::App,
        Some("service") => DeployableRole::Service,
        _ => return Ok(None),
    };
    if !manifest
        .layers
        .iter()
        .any(|layer| layer.media_type == HELM_CHART_LAYER)
    {
        return Err(invalid(
            "annotated Helm manifest has no chart content layer",
        ));
    }
    let raw_tags = annotations.tags.as_deref().unwrap_or_default();
    let mut seen = HashSet::new();
    let tags = raw_tags
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty() && seen.insert(*tag))
        .map(str::to_owned)
        .collect();
    Ok(Some(DeploymentMetadata {
        role,
        namespace: Namespace::from_annotation(annotations.namespace.as_deref())?,
        title: annotations.title,
        category: annotations.category,
        tags,
        source: annotations.source,
        entry: annotations.entry.filter(|_| role == DeployableRole::App),
    }))
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, DiscoveryError> {
    serde_json::from_slice(bytes).map_err(|_| invalid("malformed registry metadata"))
}

fn credential_unavailable() -> DiscoveryError {
    DiscoveryError::new(
        DiscoveryErrorCode::CredentialUnavailable,
        "registry credential unavailable",
    )
}

fn fetch_failed() -> DiscoveryError {
    DiscoveryError::new(
        DiscoveryErrorCode::FetchFailed,
        "could not read registry metadata",
    )
}

fn discovery_limit() -> DiscoveryError {
    DiscoveryError::new(
        DiscoveryErrorCode::DiscoveryLimit,
        "registry discovery exceeded a resource limit",
    )
}

#[cfg(test)]
#[path = "ghcr_tests.rs"]
mod tests;
