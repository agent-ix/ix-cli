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
use url::{Origin, Url};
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
const MAX_CHART_BYTES: u64 = 8 * 1024 * 1024;
/// Fixed GHCR blob origin a registry redirect may name.
const BLOB_ORIGIN: &str = "https://pkg-containers.githubusercontent.com/";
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

/// Digest-verified OCI bytes for one selected package.
#[derive(Debug)]
pub struct ChartArtifact {
    manifest: Vec<u8>,
    package: Vec<u8>,
}

impl ChartArtifact {
    /// Verify OCI bytes against one selected manifest digest and its Helm content layer.
    ///
    /// # Errors
    /// Refuses bytes that do not match the pin or do not describe one Helm chart.
    #[implements("FR-107-AC-2")]
    pub fn verify(
        pin: &ChartPin,
        manifest: Vec<u8>,
        package: Vec<u8>,
    ) -> Result<Self, DiscoveryError> {
        Self::verify_digest(&pin.digest, manifest, package)
    }

    pub(crate) fn verify_digest(
        digest: &ArtifactDigest,
        manifest: Vec<u8>,
        package: Vec<u8>,
    ) -> Result<Self, DiscoveryError> {
        let layer = chart_layer(digest, &manifest)?;
        if package.len() as u64 != layer.size || digest_of(&package)? != layer.digest {
            return Err(invalid(
                "the Helm content layer does not match its digest and size",
            ));
        }
        Ok(Self { manifest, package })
    }

    /// Deployment metadata declared by the verified manifest.
    ///
    /// # Errors
    /// Refuses a manifest without a recognized IX deployment role.
    pub fn metadata(&self) -> Result<DeploymentMetadata, DiscoveryError> {
        chart_metadata(decode(&self.manifest)?)?
            .ok_or_else(|| invalid("the selected package is not an IX Helm chart"))
    }

    /// Chart name and version that Helm recorded in the manifest, as `<name>-<version>`.
    pub(crate) fn label(manifest: &[u8]) -> Option<String> {
        let annotations = decode::<Labelled>(manifest).ok()?.annotations;
        Some(format!("{}-{}", annotations.name?, annotations.version?))
    }

    /// Exact resolved OCI manifest bytes.
    #[must_use]
    pub fn manifest(&self) -> &[u8] {
        &self.manifest
    }

    /// Exact verified Helm content layer bytes.
    #[must_use]
    pub fn package(&self) -> &[u8] {
        &self.package
    }
}

/// Read-only transport for an explicit public chart and its pinned package.
pub trait PublicChartSource {
    /// Resolve the latest chart in one exact OCI repository anonymously.
    ///
    /// # Errors
    /// Returns a typed access, integrity or discovery error.
    fn public_chart(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<Chart, DiscoveryError>;

    /// Acquire exact pinned bytes, anonymously unless the source holds a granted credential.
    ///
    /// # Errors
    /// Returns a typed access or artifact identity error.
    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError>;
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

/// Lookup for invocations that have no authority to read a registry credential.
struct NoCredential;

impl RegistryCredentialLookup for NoCredential {
    fn registry_credential(
        &self,
        _: &GhcrOrganization,
    ) -> Result<RegistryCredential, DiscoveryError> {
        Err(credential_unavailable())
    }
}

/// Native HTTPS adapter for the fixed GitHub Packages and GHCR origins.
///
/// Only a chart blob read follows a redirect, once and to the fixed blob origin.
pub struct Ghcr<'a> {
    agent: ureq::Agent,
    lookup: &'a dyn RegistryCredentialLookup,
    github: Url,
    registry: Url,
    blobs: Origin,
}

impl Ghcr<'static> {
    /// Creates an adapter that cannot obtain a registry credential.
    ///
    /// # Errors
    /// Returns a diagnostic if the built-in HTTPS endpoints cannot be parsed.
    pub fn anonymous() -> Result<Self, DiscoveryError> {
        Self::new(&NoCredential)
    }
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
            BLOB_ORIGIN,
        )
    }

    fn with_endpoints(
        lookup: &'a dyn RegistryCredentialLookup,
        tls: TlsConfig,
        github: &str,
        registry: &str,
        blobs: &str,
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
            blobs: Url::parse(blobs).map_err(|_| fetch_failed())?.origin(),
        })
    }
}

impl ChartSource for Ghcr<'_> {
    #[implements("FR-091-AC-1", "FR-091-AC-2")]
    fn discover(&self, organization: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        let credential = self.lookup.registry_credential(organization)?;
        let github = authorization("Bearer", &credential.0)?;
        let registry = token_authorization(&credential)?;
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

impl PublicChartSource for Ghcr<'_> {
    #[implements("FR-107-AC-2", "FR-107-AC-5", "FR-114-AC-1")]
    fn public_chart(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        let start = Instant::now();
        let token = self.registry_token(organization, repository, None, start)?;
        let mut last: Option<String> = None;
        let mut best: Option<(ChartTag, Option<Version>)> = None;
        for _ in 0..MAX_PAGES {
            let mut url = self.repository_url(organization, repository, &["tags", "list"])?;
            url.query_pairs_mut().append_pair("n", "100");
            if let Some(last) = &last {
                url.query_pairs_mut().append_pair("last", last);
            }
            let (body, next) = self.get(&url, "application/json", &token, start)?;
            let tags: TagList = decode(&body)?;
            if tags.tags.len() > 100 {
                return Err(discovery_limit());
            }
            for tag in &tags.tags {
                let tag = ChartTag::try_new(tag)?;
                let parsed = helm_tag_version(&tag);
                let use_tag = match (&parsed, &best) {
                    (_, None) | (Some(_), Some((_, None))) => true,
                    (Some(candidate), Some((_, Some(current)))) => {
                        candidate.cmp_precedence(current).is_gt()
                    }
                    _ => false,
                };
                if use_tag {
                    best = Some((tag, parsed));
                }
            }
            if !next {
                let (version, _) =
                    best.ok_or_else(|| invalid("public chart has no valid registry tag"))?;
                let url = self.repository_url(
                    organization,
                    repository,
                    &["manifests", version.as_str()],
                )?;
                let (body, _) = self.get(&url, MANIFESTS, &token, start)?;
                let metadata = chart_metadata(decode(&body)?)?.ok_or_else(|| {
                    invalid("the selected public package is not an IX Helm chart")
                })?;
                return Ok(Chart {
                    pin: ChartPin {
                        organization: organization.clone(),
                        repository: repository.clone(),
                        version,
                        digest: digest_of(&body)?,
                    },
                    metadata,
                });
            }
            let next = tags.tags.last().ok_or_else(discovery_limit)?.clone();
            if last.as_ref() == Some(&next) {
                return Err(discovery_limit());
            }
            last = Some(next);
        }
        Err(discovery_limit())
    }

    #[implements("FR-107-AC-2", "FR-107-AC-5", "FR-114-AC-1")]
    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        self.artifact(pin, None)
    }
}

/// Registry reads that use the host credential only after an anonymous refusal.
pub struct AuthorizedCharts<'a>(Ghcr<'a>);

impl<'a> AuthorizedCharts<'a> {
    /// Grants pinned chart reads the credential lookup of `registry`.
    #[must_use]
    pub const fn new(registry: Ghcr<'a>) -> Self {
        Self(registry)
    }
}

impl ChartSource for AuthorizedCharts<'_> {
    fn discover(&self, organization: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        self.0.discover(organization)
    }
}

impl PublicChartSource for AuthorizedCharts<'_> {
    fn public_chart(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        self.0.public_chart(organization, repository)
    }

    #[implements("FR-107-AC-6")]
    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        match self.0.artifact(pin, None) {
            Err(error) if error.code() == DiscoveryErrorCode::Authentication => {
                let credential = self.0.lookup.registry_credential(&pin.organization)?;
                self.0
                    .artifact(pin, Some(&token_authorization(&credential)?))
            }
            result => result,
        }
    }
}

/// Authorization of the host credential for the registry token endpoint.
fn token_authorization(credential: &RegistryCredential) -> Result<HeaderValue, DiscoveryError> {
    let credentials = Zeroizing::new(format!("x:{}", *credential.0));
    let encoded = Zeroizing::new(STANDARD.encode(credentials.as_bytes()));
    authorization("Basic", &encoded)
}

impl Ghcr<'_> {
    fn artifact(
        &self,
        pin: &ChartPin,
        credential: Option<&HeaderValue>,
    ) -> Result<ChartArtifact, DiscoveryError> {
        let start = Instant::now();
        let token = self.registry_token(&pin.organization, &pin.repository, credential, start)?;
        let url = self.repository_url(
            &pin.organization,
            &pin.repository,
            &["manifests", pin.digest.as_str()],
        )?;
        let (manifest, _) = self.get(&url, MANIFESTS, &token, start)?;
        let layer = chart_layer(&pin.digest, &manifest)?;
        let url = self.repository_url(
            &pin.organization,
            &pin.repository,
            &["blobs", layer.digest.as_str()],
        )?;
        let package = self.chart_blob(&url, &token, layer.size, start)?;
        ChartArtifact::verify(pin, manifest, package)
    }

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
        let registry = self.registry_token(
            &chart.organization,
            &chart.repository,
            Some(credential),
            start,
        )?;
        let url = self.repository_url(
            &chart.organization,
            &chart.repository,
            &["manifests", chart.digest.as_str()],
        )?;
        let (bytes, _) = self.get(&url, MANIFESTS, &registry, start)?;
        if chart.digest != digest_of(&bytes)? {
            return Err(invalid(
                "the OCI manifest does not match the selected digest",
            ));
        }
        decode(&bytes)
    }

    fn registry_token(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
        credential: Option<&HeaderValue>,
        start: Instant,
    ) -> Result<HeaderValue, DiscoveryError> {
        let mut endpoint_token = endpoint(&self.registry, &["token"])?;
        endpoint_token
            .query_pairs_mut()
            .append_pair("service", "ghcr.io")
            .append_pair(
                "scope",
                &format!("repository:{organization}/{repository}:pull"),
            );
        let (bytes, _) = self.get_bytes(
            &endpoint_token,
            "application/json",
            credential,
            MAX_RESPONSE_BYTES,
            start,
        )?;
        let token: TokenResponse = decode(&Zeroizing::new(bytes))?;
        let token = RegistryCredential::try_new(token.token)?;
        authorization("Bearer", &token.0)
    }

    fn repository_url(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
        segments: &[&str],
    ) -> Result<Url, DiscoveryError> {
        let mut url = endpoint(&self.registry, &["v2", organization.as_str()])?;
        url.path_segments_mut()
            .map_err(|()| fetch_failed())?
            .extend(repository.as_str().split('/'))
            .extend(segments);
        Ok(url)
    }

    fn get(
        &self,
        url: &Url,
        accept: &str,
        credential: &HeaderValue,
        start: Instant,
    ) -> Result<(Vec<u8>, bool), DiscoveryError> {
        self.get_bytes(url, accept, Some(credential), MAX_RESPONSE_BYTES, start)
    }

    fn get_bytes(
        &self,
        url: &Url,
        accept: &str,
        credential: Option<&HeaderValue>,
        limit: u64,
        start: Instant,
    ) -> Result<(Vec<u8>, bool), DiscoveryError> {
        let response = self.request(url, accept, credential, start)?;
        read_response(response, limit, start)
    }

    fn request(
        &self,
        url: &Url,
        accept: &str,
        credential: Option<&HeaderValue>,
        start: Instant,
    ) -> Result<ureq::http::Response<ureq::Body>, DiscoveryError> {
        if start.elapsed() >= DISCOVERY_TIMEOUT {
            return Err(discovery_limit());
        }
        let mut request = self.agent.get(url.as_str()).header("accept", accept);
        if let Some(credential) = credential {
            request = request.header("authorization", credential.clone());
        }
        request.call().map_err(|error| match error {
            ureq::Error::StatusCode(401 | 403) => DiscoveryError::new(
                DiscoveryErrorCode::Authentication,
                "registry metadata access was refused",
            ),
            _ => fetch_failed(),
        })
    }

    fn chart_blob(
        &self,
        url: &Url,
        token: &HeaderValue,
        limit: u64,
        start: Instant,
    ) -> Result<Vec<u8>, DiscoveryError> {
        let response = self.request(url, HELM_CHART_LAYER, Some(token), start)?;
        let response = if response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|header| header.to_str().ok())
                .and_then(|url| Url::parse(url).ok())
                .filter(|url| {
                    url.origin() == self.blobs
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none()
                })
                .ok_or_else(fetch_failed)?;
            self.request(&location, HELM_CHART_LAYER, None, start)?
        } else {
            response
        };
        read_response(response, limit, start).map(|(bytes, _)| bytes)
    }
}

fn read_response(
    response: ureq::http::Response<ureq::Body>,
    limit: u64,
    start: Instant,
) -> Result<(Vec<u8>, bool), DiscoveryError> {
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
        .limit(limit)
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

struct ContentLayer {
    digest: ArtifactDigest,
    size: u64,
}

/// Select the one Helm content layer of a manifest that matches `digest`.
fn chart_layer(digest: &ArtifactDigest, manifest: &[u8]) -> Result<ContentLayer, DiscoveryError> {
    if digest_of(manifest)? != *digest {
        return Err(invalid(
            "the OCI manifest does not match the selected digest",
        ));
    }
    let manifest: Manifest = decode(manifest)?;
    if manifest.schema_version != 2
        || manifest
            .config
            .is_none_or(|part| part.media_type != HELM_CONFIG)
    {
        return Err(invalid("the OCI manifest does not describe a Helm chart"));
    }
    let mut layers = manifest
        .layers
        .into_iter()
        .filter(|part| part.media_type == HELM_CHART_LAYER);
    let layer = layers
        .next()
        .filter(|_| layers.next().is_none())
        .ok_or_else(|| invalid("the Helm manifest has an ambiguous content layer"))?;
    let (Some(digest), Some(size)) = (layer.digest, layer.size) else {
        return Err(invalid("the Helm content layer has no exact identity"));
    };
    if size == 0 || size > MAX_CHART_BYTES {
        return Err(discovery_limit());
    }
    Ok(ContentLayer { digest, size })
}

pub(crate) fn digest_of(bytes: &[u8]) -> Result<ArtifactDigest, DiscoveryError> {
    let mut result = String::from("sha256:");
    for byte in digest(&SHA256, bytes).as_ref() {
        write!(&mut result, "{byte:02x}").map_err(|_| fetch_failed())?;
    }
    ArtifactDigest::try_from(result).map_err(|_| invalid("invalid OCI digest"))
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
struct TagList {
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u8,
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Vec<Descriptor>,
    #[serde(default)]
    annotations: ChartAnnotations,
}

#[derive(Deserialize)]
struct Labelled {
    annotations: ChartLabel,
}

#[derive(Deserialize)]
struct ChartLabel {
    #[serde(rename = "org.opencontainers.image.title")]
    name: Option<String>,
    #[serde(rename = "org.opencontainers.image.version")]
    version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    media_type: String,
    digest: Option<ArtifactDigest>,
    size: Option<u64>,
}

/// Deployment annotations that a chart declares for discovery.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ChartAnnotations {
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

impl ChartAnnotations {
    /// Normalizes the annotations, or returns none for a chart that is not deployable.
    ///
    /// # Errors
    /// Refuses an invalid namespace.
    pub fn metadata(self) -> Result<Option<DeploymentMetadata>, DiscoveryError> {
        let role = match self.role.as_deref() {
            Some("app") => DeployableRole::App,
            Some("service") => DeployableRole::Service,
            _ => return Ok(None),
        };
        let mut seen = HashSet::new();
        let tags = self
            .tags
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty() && seen.insert(*tag))
            .map(str::to_owned)
            .collect();
        Ok(Some(DeploymentMetadata {
            role,
            namespace: Namespace::from_annotation(self.namespace.as_deref())?,
            title: self.title,
            category: self.category,
            tags,
            source: self.source,
            entry: self.entry.filter(|_| role == DeployableRole::App),
        }))
    }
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
    let Some(metadata) = manifest.annotations.metadata()? else {
        return Ok(None);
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
    Ok(Some(metadata))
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
