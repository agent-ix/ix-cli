// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Digest-bound local chart packages (FR-105 and FR-107).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use flate2::read::GzDecoder;
use ix_discovery::{
    Chart, ChartAnnotations, ChartArtifact, ChartTag, DeployableOrigin, DeployableRole,
    DeploymentMetadata, Namespace, PinnedServer,
};
use ix_marketplace::{ArtifactDigest, ArtifactIdentity, ContributionRef};
use ix_trace_rs::implements;
use serde::Deserialize;

use crate::error::{conflict, invalid, unavailable};
use crate::grant::Grant;
use crate::plan::SourceBuild;
use crate::values::{MAX_INPUT, decode, read_bounded};
use crate::{
    ChildPreview, DeployError, DesiredRelease, Plan, ReleaseKey, ReleaseName, RenderScope, Values,
};

/// Organization whose registry charts may carry a capability of `crate::grant`.
const FIRST_PARTY: &str = "agent-ix";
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
    /// Whether the operator selected this OCI repository without a registry grant.
    pub anonymous_public: bool,
}

/// A chart definition the module host admitted from one exact artifact.
pub struct AdmittedChart<'a> {
    /// Artifact that supplied the definition.
    pub artifact: &'a ArtifactIdentity,
    /// Server contribution that declares the chart.
    pub contribution: &'a ContributionRef,
    /// Digest of the chart archive that the host read from the admitted artifact.
    pub digest: &'a ArtifactDigest,
    /// Local chart archive extracted from the admitted artifact.
    pub archive: &'a Path,
}

/// An active marketplace server with its exact receipt lease and chart definition.
pub struct ServerPackage<'a, L> {
    /// Discovery handoff that owns the lease.
    pub server: PinnedServer<L>,
    /// Definition from the admitted artifact, when it supplies one.
    pub chart: Option<AdmittedChart<'a>>,
    /// Contributed values applied above chart defaults and below the operator's.
    pub defaults: Option<Values>,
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
struct Metadata {
    name: String,
    version: Option<String>,
    #[serde(default)]
    dependencies: Vec<Subchart>,
    annotations: Option<yaml_serde::Value>,
}

#[derive(Deserialize)]
struct Subchart {
    name: String,
    alias: Option<String>,
    version: Option<String>,
}

impl Subchart {
    /// Name under which Helm renders this child.
    fn release_name(&self) -> Result<ReleaseName, DeployError> {
        ReleaseName::try_new(self.alias.as_deref().unwrap_or(&self.name))
    }
}

struct PackageContents {
    metadata: Metadata,
    contracts: Vec<BundledContract>,
}

struct BundledContract {
    /// Chart name of the top-level bundled child, or none for the selected chart.
    child: Option<String>,
    bytes: Vec<u8>,
}

/// Declarations that need the rendered child set before they become requirements.
pub(crate) struct PendingImage {
    /// Rendered child name, which is its alias when one is declared, to its chart name.
    dependencies: BTreeMap<ReleaseName, ReleaseName>,
    contracts: Vec<BundledContract>,
    anonymous_public: bool,
}

impl PendingImage {
    /// Keep only the child rows and credential contracts of rendered children.
    #[implements(
        "FR-107-AC-1",
        "FR-107-AC-3",
        "FR-113-AC-1",
        "FR-113-AC-2",
        "FR-181-AC-7",
        "FR-181-AC-8"
    )]
    pub(crate) fn bind(
        self,
        release: &mut DesiredRelease,
        rendered: &RenderScope,
    ) -> Result<(), DeployError> {
        if self.anonymous_public
            && (rendered.registry_named()
                || rendered.registry_pull()
                || rendered.foreign_secret().is_some()
                || rendered.foreign_account().is_some())
        {
            return Err(ungranted(&release.key));
        }
        if release.authority.is_some() {
            if rendered.registry_named() {
                return Err(ungranted(&release.key));
            }
            if let Some((namespace, name)) = rendered.foreign_secret() {
                return Err(unavailable(format!(
                    "The module chart of {} names Secret {namespace}/{name}, which its release does not create, and no operator grant covers it.",
                    release.key.name().as_str()
                )));
            }
            if let Some((namespace, name)) = rendered.foreign_account() {
                return Err(unavailable(format!(
                    "The module chart of {} runs a pod as ServiceAccount {namespace}/{name}, which its release does not create, and no operator grant covers it.",
                    release.key.name().as_str()
                )));
            }
        }
        let children = rendered.children();
        if children
            .iter()
            .any(|child| !self.dependencies.contains_key(*child))
        {
            return Err(conflict(
                "A rendered child is absent from the pinned chart dependencies.",
            ));
        }
        release
            .child_rows
            .retain(|row| children.contains(&row.name));
        release.pull_secret = rendered.registry_pull();
        for contract in self.contracts {
            if let Some(chart) = &contract.child {
                let mut aliases = self
                    .dependencies
                    .iter()
                    .filter(|(_, name)| name.as_str() == chart)
                    .map(|(alias, _)| alias)
                    .peekable();
                if aliases.peek().is_none() {
                    return Err(conflict(
                        "A bundled credential contract belongs to an undeclared dependency.",
                    ));
                }
                if !aliases.any(|alias| children.contains(alias)) {
                    continue;
                }
            }
            let contracts = crate::credentials::parse(
                &contract.bytes,
                &release.key,
                &release.workload_namespace,
            )?;
            if self.anonymous_public && !contracts.is_empty() {
                return Err(ungranted(&release.key));
            }
            release.secrets.extend(contracts);
        }
        Ok(())
    }

    /// Refuse every declared Secret, because a module artifact grants no credential source.
    #[implements("FR-181-AC-7")]
    fn refuse_credentials(
        &self,
        key: &ReleaseKey,
        namespace: &Namespace,
    ) -> Result<(), DeployError> {
        for contract in &self.contracts {
            if !crate::credentials::parse(&contract.bytes, key, namespace)?.is_empty() {
                return Err(ungranted(key));
            }
        }
        Ok(())
    }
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
    let pin = &package.chart.pin;
    let stored = |path| {
        read_bounded(path)
            .map_err(|_| unavailable("The pinned OCI chart bytes are unavailable locally."))
    };
    let artifact = ChartArtifact::verify(pin, stored(package.manifest)?, stored(package.archive)?)
        .map_err(|_| conflict("The local OCI chart bytes do not match the selected pin."))?;
    let mut identity = [0; 32];
    identity.copy_from_slice(digest(&SHA256, artifact.manifest()).as_ref());
    let mut release = release(
        Artifact {
            name: pin.repository.name(),
            metadata: &package.chart.metadata,
            bytes: artifact.package(),
            identity,
            provenance: format!(
                "oci://ghcr.io/{}/{}@{}",
                pin.organization,
                pin.repository,
                pin.digest.as_str()
            ),
        },
        package.site,
        options,
    )?;
    if pin.organization.as_str() == FIRST_PARTY && !package.anonymous_public {
        release.grant = Grant::of(&release.key);
    }
    if let Some(pending) = &mut release.pending_image {
        pending.anonymous_public = package.anonymous_public;
    }
    Ok(release)
}

/// Prepare one release from an active marketplace server and its admitted chart.
///
/// The release owns the exact handoff, so its lease lives as long as the plan.
///
/// # Errors
/// Refuses a server without an admitted chart definition, a definition from another
/// artifact or contribution, and an archive that does not match its digest.
#[implements("FR-105-AC-1")]
pub fn plan_server<L: 'static>(
    cluster: String,
    package: ServerPackage<'_, L>,
    options: &ImageOptions<'_>,
) -> Result<Plan, DeployError> {
    Plan::new(cluster, vec![server_release(package, options)?])
}

fn ungranted(release: &ReleaseKey) -> DeployError {
    unavailable(format!(
        "The selected chart of {} needs a deployment credential, and no operator grant covers it.",
        release.name().as_str()
    ))
}

/// Prepare one marketplace release that owns its exact handoff.
#[implements("FR-105-AC-1", "FR-181-AC-3")]
pub(crate) fn server_release<L: 'static>(
    package: ServerPackage<'_, L>,
    options: &ImageOptions<'_>,
) -> Result<DesiredRelease, DeployError> {
    let deployable = package.server.deployable();
    let DeployableOrigin::Marketplace {
        artifact,
        contribution,
        ..
    } = &deployable.origin
    else {
        return Err(conflict("The selected server has no marketplace origin."));
    };
    let chart = package.chart.ok_or_else(|| {
        unavailable("The active marketplace server supplies no admitted chart definition.")
    })?;
    if chart.artifact != artifact || chart.contribution != contribution {
        return Err(conflict(
            "The admitted chart definition belongs to another marketplace artifact.",
        ));
    }
    let bytes = read_bounded(chart.archive)
        .map_err(|_| unavailable("The admitted chart archive is unavailable locally."))?;
    if chart_digest(&bytes)? != *chart.digest {
        return Err(conflict(
            "The chart archive does not match its admitted definition.",
        ));
    }
    let mut identity = [0; 32];
    identity.copy_from_slice(digest(&SHA256, &bytes).as_ref());
    let mut release = release(
        Artifact {
            name: &contribution.name,
            metadata: &deployable.metadata,
            bytes: &bytes,
            identity,
            provenance: format!(
                "{}@{}",
                deployable.origin.provider(),
                artifact.digest.as_str()
            ),
        },
        package.site,
        options,
    )?;
    release.grant = Grant::openshell_module(&release.key, chart.digest.as_str());
    if let Some(pending) = &release.pending_image {
        pending.refuse_credentials(&release.key, &release.workload_namespace)?;
    }
    release.layers.splice(..0, package.defaults);
    release.authority = Some(Box::new(package.server));
    Ok(release)
}

/// Chart bytes that already matched their selected identity.
struct Artifact<'a> {
    name: &'a str,
    metadata: &'a DeploymentMetadata,
    bytes: &'a [u8],
    identity: [u8; 32],
    provenance: String,
}

fn release(
    artifact: Artifact<'_>,
    site: Option<(PathBuf, Values)>,
    options: &ImageOptions<'_>,
) -> Result<DesiredRelease, DeployError> {
    let mut entries_left = MAX_ENTRIES;
    let mut bytes_left = MAX_UNPACKED;
    let PackageContents {
        metadata,
        contracts,
    } = inspect(artifact.bytes, 0, &mut entries_left, &mut bytes_left)?;
    let name = ReleaseName::try_new(artifact.name)?;
    if metadata.name != name.as_str() {
        return Err(conflict(
            "The packaged chart name differs from the selected chart identity.",
        ));
    }
    let declared = &artifact.metadata.namespace;
    let workloads = options
        .namespace
        .clone()
        .unwrap_or_else(|| declared.clone());
    let app = artifact.metadata.role == DeployableRole::App;
    let namespace = if app {
        declared.clone()
    } else {
        workloads.clone()
    };
    let dependencies = declared_children(&metadata)?;
    let (settings, rows) = if app {
        umbrella_inputs(&metadata, options)?
    } else {
        (service_settings(&name, options), Vec::new())
    };
    let staging =
        tempfile::tempdir().map_err(|_| unavailable("Cannot stage the verified chart package."))?;
    let chart = staging.path().join("chart.tgz");
    fs::write(&chart, artifact.bytes)
        .map_err(|_| unavailable("Cannot stage the verified chart package."))?;
    let (site_path, layers) = site.map_or_else(
        || (None, Vec::new()),
        |(path, values)| (Some(path), vec![values]),
    );
    Ok(DesiredRelease {
        key: ReleaseKey::new(name, namespace),
        chart_name: metadata.name,
        chart,
        staging,
        layers,
        settings,
        prerequisites: Vec::new(),
        site_path,
        source_build: SourceBuild::None,
        local_build: None,
        refresh_dependencies: false,
        source: false,
        grant: None,
        provenance: artifact.provenance,
        workload_namespace: workloads,
        child_rows: rows,
        chart_identity: artifact.identity,
        secrets: Vec::new(),
        pull_secret: false,
        pending_image: Some(PendingImage {
            dependencies,
            contracts,
            anonymous_public: false,
        }),
        scope: None,
        authority: None,
    })
}

/// Map each rendered child name to its chart name.
fn declared_children(
    metadata: &Metadata,
) -> Result<BTreeMap<ReleaseName, ReleaseName>, DeployError> {
    let mut children = BTreeMap::new();
    for dependency in &metadata.dependencies {
        let child = dependency.release_name()?;
        if children
            .insert(child, ReleaseName::try_new(&dependency.name)?)
            .is_some()
        {
            return Err(conflict("A chart declares duplicate child identities."));
        }
    }
    Ok(children)
}

#[implements("FR-107-AC-3", "FR-108-AC-3")]
fn umbrella_inputs(
    metadata: &Metadata,
    options: &ImageOptions<'_>,
) -> Result<(BTreeMap<String, String>, Vec<ChildPreview>), DeployError> {
    if metadata.dependencies.is_empty() {
        return Err(invalid(
            "The selected umbrella declares no chart dependencies.",
        ));
    }
    let mut settings = options.settings.clone();
    let mut rows = Vec::new();
    if let Some(tag) = options.image_tag {
        settings.insert("global.imageTag".to_owned(), tag.to_owned());
    }
    for dependency in &metadata.dependencies {
        let child = dependency.release_name()?;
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
    Ok((settings, rows))
}

#[implements("FR-108-AC-3")]
fn service_settings(name: &ReleaseName, options: &ImageOptions<'_>) -> BTreeMap<String, String> {
    let mut settings = options.settings.clone();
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
    settings
}

/// Identity of the exact chart archive bytes.
pub(crate) fn chart_digest(bytes: &[u8]) -> Result<ArtifactDigest, DeployError> {
    let digest = hex::encode(digest(&SHA256, bytes));
    ArtifactDigest::try_new(&format!("sha256:{digest}"))
        .map_err(|_| invalid("The chart archive has no valid digest."))
}

/// Deployment metadata that a packaged chart declares through its annotations.
#[implements("FR-181-AC-4")]
pub(crate) fn declared_metadata(bytes: &[u8]) -> Result<DeploymentMetadata, DeployError> {
    inspect(bytes, 0, &mut { MAX_ENTRIES }, &mut { MAX_UNPACKED })?
        .metadata
        .annotations
        .and_then(|value| yaml_serde::from_value::<ChartAnnotations>(value).ok())
        .and_then(|annotations| annotations.metadata().ok().flatten())
        .ok_or_else(|| {
            invalid("The packaged chart declares no valid deployable role and namespace.")
        })
}

/// Release name and chart name of each dependency that a verified chart package bundles.
///
/// # Errors
/// Refuses an unreadable or malformed archive and an invalid dependency name.
#[implements("FR-161-AC-1")]
pub fn bundled_releases(archive: &Path) -> Result<BTreeMap<ReleaseName, ReleaseName>, DeployError> {
    let bytes = read_bounded(archive)?;
    let metadata = inspect(&bytes, 0, &mut { MAX_ENTRIES }, &mut { MAX_UNPACKED })?.metadata;
    declared_children(&metadata)
}

/// Name and version that a chart archive declares, in Helm's `<name>-<version>` form.
///
/// # Errors
/// Refuses an unreadable or malformed archive.
#[implements("FR-183-AC-2", "FR-183-AC-4")]
pub fn chart_label(archive: &Path) -> Result<String, DeployError> {
    let (name, version) = packaged_chart(&read_bounded(archive)?)?;
    Ok(format!("{name}-{version}"))
}

/// Name and version that a packaged chart declares for itself.
pub(crate) fn packaged_chart(bytes: &[u8]) -> Result<(String, String), DeployError> {
    let metadata = inspect(bytes, 0, &mut { MAX_ENTRIES }, &mut { MAX_UNPACKED })?.metadata;
    Ok((metadata.name, metadata.version.unwrap_or_default()))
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
    let mut directories = BTreeMap::new();
    let mut in_directories = Vec::new();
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
        let (parents, file) = subchart_path(parts.get(1..).ok_or_else(failure)?);
        let bundled_archive = matches!(file, ["charts", name] if Path::new(name).extension().is_some_and(|kind| kind == "tgz"));
        if !bundled_archive && !matches!(file, ["Chart.yaml" | "ix-local.secrets.yaml"]) {
            continue;
        }
        let mut raw = Vec::new();
        (&mut entry)
            .take(MAX_INPUT + 1)
            .read_to_end(&mut raw)
            .map_err(|_| failure())?;
        if raw.len() as u64 > MAX_INPUT {
            return Err(failure());
        }
        if bundled_archive {
            if depth >= 4 {
                return Err(failure());
            }
            let nested = inspect(&raw, depth + 1, entries_left, bytes_left)?;
            for contract in nested.contracts {
                if let Some(directory) = parents.first() {
                    in_directories.push(((*directory).to_owned(), contract.bytes));
                } else {
                    contracts.push(BundledContract {
                        child: Some(nested.metadata.name.clone()),
                        bytes: contract.bytes,
                    });
                }
            }
        } else if matches!(file, ["Chart.yaml"]) {
            match parents.as_slice() {
                [] => metadata = Some(decode(&raw).ok_or_else(failure)?),
                [directory] => {
                    let child: Metadata = decode(&raw).ok_or_else(failure)?;
                    directories.insert((*directory).to_owned(), child.name);
                }
                _ => (),
            }
        } else if let Some(directory) = parents.first() {
            in_directories.push(((*directory).to_owned(), raw));
        } else {
            contracts.push(BundledContract {
                child: None,
                bytes: raw,
            });
        }
    }
    for (directory, bytes) in in_directories {
        let child = directories.get(&directory).ok_or_else(failure)?.clone();
        contracts.push(BundledContract {
            child: Some(child),
            bytes,
        });
    }
    Ok(PackageContents {
        metadata: metadata.ok_or_else(failure)?,
        contracts,
    })
}

/// Split a packaged path into its enclosing `charts/<name>` directories and the rest.
fn subchart_path<'a>(mut path: &'a [&'a str]) -> (Vec<&'a str>, &'a [&'a str]) {
    let mut parents = Vec::new();
    while let ["charts", child, rest @ ..] = path
        && !rest.is_empty()
    {
        parents.push(*child);
        path = rest;
    }
    (parents, path)
}
