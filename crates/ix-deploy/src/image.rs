// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Digest-bound local chart packages (FR-105 and FR-107).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use flate2::read::GzDecoder;
use ix_discovery::{Chart, ChartTag, DeployableRole, Namespace};
use ix_marketplace::ArtifactDigest;
use ix_trace_rs::implements;
use serde::Deserialize;

use crate::error::{conflict, invalid, unavailable};
use crate::values::{MAX_INPUT, read_bounded};
use crate::{ChildPreview, DeployError, DesiredRelease, Plan, ReleaseKey, ReleaseName, Values};

const CHART_LAYER: &str = "application/vnd.cncf.helm.chart.content.v1.tar+gzip";
const MAX_ENTRIES: usize = 2048;
const MAX_UNPACKED: u64 = 32 * 1024 * 1024;

/// A discovered chart selection and previously acquired local OCI bytes.
pub struct ImagePackage<'a> {
    /// Exact selected registry package, manifest digest and normalized chart metadata.
    pub chart: &'a Chart,
    /// Local manifest corresponding to the selected digest.
    pub manifest: &'a Path,
    /// Local tarball corresponding to the manifest's chart layer.
    pub archive: &'a Path,
    /// Operator-owned values captured before artifact access, when present.
    pub site: Option<(PathBuf, Values)>,
}

/// Image-mode overrides resolved by the host.
pub struct ImageOptions<'a> {
    /// Standalone release override or separate legacy umbrella child namespace.
    pub namespace: Option<Namespace>,
    /// Explicit image tag, with chart defaults preserved when omitted.
    pub image_tag: Option<&'a str>,
    /// Additional IX-computed Helm values.
    pub settings: &'a BTreeMap<String, String>,
    /// Canonical JSON allowlist applied only to auth-service.
    pub auth_audience: Option<&'a str>,
    /// Known child rows excluded by explicit filters.
    pub excluded_children: &'a BTreeSet<ReleaseName>,
    /// Explicitly requested, known advertised versions for child reporting.
    pub advertised_versions: &'a BTreeMap<ReleaseName, ChartTag>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u8,
    layers: Vec<Layer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Layer {
    media_type: String,
    digest: ArtifactDigest,
    size: u64,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    #[serde(default)]
    dependencies: Vec<Subchart>,
}

#[derive(Deserialize)]
struct Subchart {
    name: String,
    alias: Option<String>,
    version: Option<String>,
}

struct PackageContents {
    metadata: Metadata,
    contracts: Vec<Vec<u8>>,
}

/// Prepare one release per selected image chart, with no transport or credential lookup.
///
/// # Errors
/// Refuses a missing or unverified package, malformed archive, or conflicting selection.
#[implements(
    "FR-105-AC-1",
    "FR-107-AC-1",
    "FR-107-AC-2",
    "FR-107-AC-3",
    "FR-108-AC-3"
)]
pub fn plan_image(
    cluster: String,
    packages: Vec<ImagePackage<'_>>,
    options: &ImageOptions<'_>,
) -> Result<Plan, DeployError> {
    let releases = packages
        .into_iter()
        .map(|package| make_release(package, options))
        .collect::<Result<Vec<_>, _>>()?;
    Plan::new(cluster, releases)
}

fn make_release(
    package: ImagePackage<'_>,
    options: &ImageOptions<'_>,
) -> Result<DesiredRelease, DeployError> {
    let manifest_bytes = read_bounded(package.manifest)
        .map_err(|_| unavailable("The pinned OCI chart manifest is unavailable locally."))?;
    if !matches_digest(&manifest_bytes, &package.chart.pin.digest) {
        return Err(conflict(
            "The local OCI manifest does not match the selected chart pin.",
        ));
    }
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| invalid("The selected OCI manifest is malformed."))?;
    let mut layers = manifest
        .layers
        .iter()
        .filter(|layer| layer.media_type == CHART_LAYER);
    let layer = layers
        .next()
        .filter(|_| manifest.schema_version == 2 && layers.next().is_none())
        .ok_or_else(|| invalid("The selected OCI manifest must contain one Helm chart layer."))?;
    let bytes = read_bounded(package.archive)
        .map_err(|_| unavailable("The pinned OCI chart package is unavailable locally."))?;
    if bytes.len() as u64 != layer.size || !matches_digest(&bytes, &layer.digest) {
        return Err(conflict(
            "The chart package does not match the pinned OCI content layer.",
        ));
    }
    let mut entries_left = MAX_ENTRIES;
    let mut bytes_left = MAX_UNPACKED;
    let PackageContents {
        metadata,
        contracts,
    } = inspect(&bytes, 0, &mut entries_left, &mut bytes_left)?;
    let name = ReleaseName::try_new(package.chart.pin.repository.name())?;
    if metadata.name != name.as_str() {
        return Err(conflict(
            "The packaged chart name differs from the selected chart identity.",
        ));
    }
    let declared = &package.chart.metadata.namespace;
    let workloads = options
        .namespace
        .clone()
        .unwrap_or_else(|| declared.clone());
    let app = package.chart.metadata.role == DeployableRole::App;
    let namespace = if app {
        declared.clone()
    } else {
        workloads.clone()
    };
    let mut settings = options.settings.clone();
    let mut rows = Vec::new();
    if app {
        if metadata.dependencies.is_empty() {
            return Err(invalid(
                "The selected umbrella declares no chart dependencies.",
            ));
        }
        if let Some(tag) = options.image_tag {
            settings.insert("global.imageTag".to_owned(), tag.to_owned());
        }
        for dependency in &metadata.dependencies {
            let child =
                ReleaseName::try_new(dependency.alias.as_deref().unwrap_or(&dependency.name))?;
            if matches!(options.image_tag, None | Some("latest")) {
                settings.insert(
                    format!("{}.ix-service.image.pullPolicy", child.as_str()),
                    "Always".to_owned(),
                );
            }
            if dependency.name == "auth-service" {
                crate::values::auth_service(
                    &mut settings,
                    &format!("{}.", child.as_str()),
                    options.auth_audience,
                );
            }
            let declared_name = ReleaseName::try_new(&dependency.name)?;
            if !options.excluded_children.contains(&declared_name) {
                rows.push(ChildPreview {
                    name: child,
                    declared_version: dependency.version.clone(),
                    advertised_version: options
                        .advertised_versions
                        .get(&declared_name)
                        .map(|version| version.as_str().to_owned()),
                });
            }
        }
    } else {
        if name.as_str() == "auth-service" {
            crate::values::auth_service(&mut settings, "", options.auth_audience);
        }
        if let Some(tag) = options.image_tag {
            settings.insert("ix-service.image.tag".to_owned(), tag.to_owned());
        }
        if matches!(options.image_tag, None | Some("latest")) {
            settings.insert(
                "ix-service.image.pullPolicy".to_owned(),
                "Always".to_owned(),
            );
        }
    }
    let staging =
        tempfile::tempdir().map_err(|_| unavailable("Cannot stage the verified chart package."))?;
    let chart = staging.path().join("chart.tgz");
    fs::write(&chart, &bytes)
        .map_err(|_| unavailable("Cannot stage the verified chart package."))?;
    let (site_path, layers) = package.site.map_or_else(
        || (None, Vec::new()),
        |(path, values)| (Some(path), vec![values]),
    );
    let mut chart_identity = [0; 32];
    chart_identity.copy_from_slice(digest(&SHA256, &manifest_bytes).as_ref());
    let pin = &package.chart.pin;
    let key = ReleaseKey::new(name, namespace);
    let mut secrets = Vec::new();
    for contract in contracts {
        secrets.extend(crate::credentials::parse(&contract, &key, &workloads)?);
    }
    Ok(DesiredRelease {
        key,
        chart,
        staging,
        layers,
        settings,
        prerequisites: Vec::new(),
        site_path,
        source_build: false,
        refresh_dependencies: false,
        source: false,
        provenance: format!(
            "oci://ghcr.io/{}/{}@{}",
            pin.organization,
            pin.repository,
            pin.digest.as_str()
        ),
        workload_namespace: workloads,
        child_rows: rows,
        chart_identity,
        secrets,
        pull_secret: true,
    })
}

fn matches_digest(bytes: &[u8], expected: &ArtifactDigest) -> bool {
    use std::fmt::Write as _;
    let mut actual = String::from("sha256:");
    for byte in digest(&SHA256, bytes).as_ref() {
        if write!(&mut actual, "{byte:02x}").is_err() {
            return false;
        }
    }
    actual == expected.as_str()
}

fn inspect(
    bytes: &[u8],
    depth: usize,
    entries_left: &mut usize,
    bytes_left: &mut u64,
) -> Result<PackageContents, DeployError> {
    let failure = || invalid("The selected Helm archive is malformed or exceeds its bounds.");
    let expanded = GzDecoder::new(bytes).take(MAX_UNPACKED + 1);
    let mut archive = tar::Archive::new(expanded);
    let mut root = None;
    let mut seen = BTreeSet::new();
    let mut metadata = None;
    let mut contracts = Vec::new();
    for entry in archive.entries().map_err(|_| failure())? {
        let mut entry = entry.map_err(|_| failure())?;
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir()) {
            return Err(failure());
        }
        *entries_left = entries_left.checked_sub(1).ok_or_else(failure)?;
        *bytes_left = bytes_left.checked_sub(entry.size()).ok_or_else(failure)?;
        let path = entry.path().map_err(|_| failure())?.into_owned();
        let parts = path
            .components()
            .map(|part| match part {
                Component::Normal(text) => text.to_str().ok_or_else(failure),
                _ => Err(failure()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let first = *parts.first().ok_or_else(failure)?;
        if root.get_or_insert_with(|| first.to_owned()) != first || !seen.insert(path.clone()) {
            return Err(failure());
        }
        if !kind.is_file() {
            continue;
        }
        let path = parts.get(1..).ok_or_else(failure)?;
        let metadata_file = matches!(path, ["Chart.yaml"]);
        let contract_file = matches!(
            path,
            ["ix-local.secrets.yaml"] | ["charts", _, "ix-local.secrets.yaml"]
        );
        let bundled_archive = matches!(path, ["charts", name] if name.ends_with(".tgz"));
        if metadata_file || contract_file || bundled_archive {
            let mut raw = Vec::new();
            (&mut entry)
                .take(MAX_INPUT + 1)
                .read_to_end(&mut raw)
                .map_err(|_| failure())?;
            if raw.len() as u64 > MAX_INPUT {
                return Err(failure());
            }
            if metadata_file {
                metadata = Some(yaml_serde::from_slice(&raw).map_err(|_| failure())?);
            } else if contract_file {
                contracts.push(raw);
            } else {
                if depth >= 4 {
                    return Err(failure());
                }
                let nested = inspect(&raw, depth + 1, entries_left, bytes_left)?;
                contracts.extend(nested.contracts);
            }
        }
    }
    Ok(PackageContents {
        metadata: metadata.ok_or_else(failure)?,
        contracts,
    })
}
