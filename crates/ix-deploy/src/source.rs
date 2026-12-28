// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Source chart selection and staging (FR-106 and FR-108).

use std::collections::BTreeMap;
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{Context, SHA256};
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::Deserialize;

use crate::constraint::satisfies;
use crate::error::{conflict, invalid, unavailable};
use crate::grant::Grant;
use crate::makefile::{loaded_images, source_build};
use crate::plan::{LocalBuild, SourceBuild, add_part};
use crate::values::{MAX_INPUT, read_bounded};
use crate::{DeployError, DesiredRelease, Plan, ReleaseKey, ReleaseName, Values, read_values};

const MAX_FILES: usize = 2048;
const MAX_CHART_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DEPTH: usize = 32;

/// Requested source selections and runtime roots.
pub struct SourceRequest<'a> {
    /// Bound cluster instance.
    pub cluster: String,
    /// Operator's explicitly selected source root.
    pub development_root: &'a Path,
    /// IX user root for operator values.
    pub config_root: &'a Path,
    /// Source service or umbrella names, in operator order.
    pub names: &'a [ReleaseName],
    /// Source option values already resolved by the host.
    pub options: SourceOptions<'a>,
}

/// Scope and value overrides for source deployment.
pub struct SourceOptions<'a> {
    /// Absolute namespace override for every selected source release.
    pub namespace: Option<Namespace>,
    /// Included service tags.
    pub include_tags: &'a [String],
    /// Excluded service tags.
    pub exclude_tags: &'a [String],
    /// Source values overlay profile.
    pub profile: &'a str,
    /// Effective configured or explicit image tag.
    pub image_tag: &'a str,
    /// Additional host-computed Helm string settings.
    pub settings: &'a BTreeMap<String, String>,
    /// Canonical JSON allowlist applied only to auth-service.
    pub auth_audience: Option<&'a str>,
    /// Force chart dependency resolution.
    pub refresh: bool,
    /// Refuse a dependency resolution requiring a remote provider.
    pub offline: bool,
}

#[derive(Deserialize)]
struct ChartMetadata {
    name: String,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
    #[serde(default)]
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    version: String,
    #[serde(default)]
    repository: String,
}

/// Resolve and capture source charts without retrieving secrets or touching the selected cluster.
///
/// # Errors
/// Refuses invalid names, paths, values, incompatible tags, and unavailable prerequisites.
#[implements(
    "FR-105-AC-1",
    "FR-106-AC-1",
    "FR-106-AC-2",
    "FR-106-AC-4",
    "FR-108-AC-1",
    "FR-108-AC-2"
)]
pub fn plan_source(request: SourceRequest<'_>) -> Result<Plan, DeployError> {
    if !matches!(
        request.options.profile,
        "local" | "demo" | "alpha" | "beta" | "prod"
    ) {
        return Err(invalid("Unknown source values profile."));
    }
    if request.names.is_empty() || request.names.iter().any(|name| name.as_str() == "all") {
        return Err(unavailable(
            "Source deployment requires explicit named checkouts.",
        ));
    }
    let user_values = request
        .names
        .iter()
        .map(|name| {
            let path = request
                .config_root
                .join("values.d")
                .join(format!("{}.yaml", name.as_str()));
            read_values(&path).map(|values| values.map(|values| (path, values)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let root = fs::canonicalize(request.development_root)
        .map_err(|_| invalid("The development root is unavailable."))?;
    let mut releases = Vec::new();
    for (name, site) in request.names.iter().zip(&user_values) {
        let checkout = checked(&root, Path::new(name.as_str()))?;
        let chart = checked(
            &checkout,
            &Path::new("helm").join(name.as_str()).join("Chart.yaml"),
        )?;
        if chart.is_file() {
            let app = chart
                .parent()
                .ok_or_else(|| invalid("Invalid source app chart path."))?;
            let app = stage_chart(app)?;
            let metadata = chart_metadata(&app.chart)?;
            let overlay = app_overlay(&app.chart, request.options.profile)?;
            for dependency in metadata.dependencies {
                let child = ReleaseName::try_new(&dependency.name)?;
                if let Some(release) = prepare(
                    &root,
                    &child,
                    Some(&checkout),
                    Some(&overlay),
                    site.as_ref(),
                    &request.options,
                )? {
                    releases.push(release);
                }
            }
        } else if let Some(release) =
            prepare(&root, name, None, None, site.as_ref(), &request.options)?
        {
            releases.push(release);
        }
    }
    if releases.is_empty() {
        return Err(invalid(
            "No local installs matched the requested tag filters.",
        ));
    }
    Plan::new(request.cluster, releases)
}

fn prepare(
    root: &Path,
    name: &ReleaseName,
    parent: Option<&Path>,
    overlay: Option<&Values>,
    site: Option<&(PathBuf, Values)>,
    options: &SourceOptions<'_>,
) -> Result<Option<DesiredRelease>, DeployError> {
    let standalone = checked(root, Path::new(name.as_str()))?;
    let (chart, checkout) = if standalone.exists() {
        if !standalone.is_dir() {
            return Err(invalid(
                "The selected standalone checkout is not a directory.",
            ));
        }
        (checked(&standalone, Path::new("helm"))?, standalone)
    } else if let Some(parent) = parent {
        let chart = checked(parent, &Path::new("helm").join(name.as_str()))?;
        (chart.clone(), chart)
    } else {
        return Err(invalid(format!(
            "Source checkout {} is missing.",
            name.as_str()
        )));
    };
    let captured = CapturedSource {
        chart: stage_chart(&chart)?,
        makefile: optional(&checked(&checkout, Path::new("Makefile"))?)?,
        contract: optional(&checked(&checkout, Path::new("ix-local.secrets.yaml"))?)?,
        provenance: chart.display().to_string(),
        checkout,
    };
    release(name, captured, overlay, site, options)
}

/// One capture of every checkout input that decides a release.
struct CapturedSource {
    chart: StagedSource,
    makefile: Option<Vec<u8>>,
    contract: Option<Vec<u8>>,
    provenance: String,
    checkout: PathBuf,
}

/// Derive a release from captured inputs only.
fn release(
    name: &ReleaseName,
    captured: CapturedSource,
    overlay: Option<&Values>,
    site: Option<&(PathBuf, Values)>,
    options: &SourceOptions<'_>,
) -> Result<Option<DesiredRelease>, DeployError> {
    let staged = captured.chart;
    let metadata = chart_metadata(&staged.chart)?;
    let tags = metadata
        .annotations
        .get("org.agent-ix.tags")
        .map_or_else(Vec::new, |raw| {
            raw.split(',').map(str::trim).collect::<Vec<_>>()
        });
    if options
        .include_tags
        .iter()
        .any(|tag| !tags.contains(&tag.as_str()))
        || options
            .exclude_tags
            .iter()
            .any(|tag| tags.contains(&tag.as_str()))
    {
        return Ok(None);
    }
    let namespace = effective_namespace(options.namespace.as_ref(), &metadata)?;
    let values = required_values(&staged.chart.join("values.yaml"))?;
    let mut layers = vec![values];
    if let Some(overlay) = overlay
        .and_then(|layer| layer.child(name.as_str()).transpose())
        .transpose()?
    {
        layers.push(overlay);
    }
    let mut site_path = None;
    if let Some((path, values)) = site {
        let layer = if overlay.is_some() {
            values.child(name.as_str())?
        } else {
            Some(values.clone())
        };
        if let Some(layer) = layer {
            layers.push(layer);
            site_path = Some(path.clone());
        }
    }
    let refresh_dependencies = options.refresh || needs_dependencies(&staged.chart, &metadata)?;
    if refresh_dependencies && options.offline {
        return Err(unavailable(
            "A source chart requires dependency resolution in offline mode.",
        ));
    }
    let source_build = captured
        .makefile
        .as_deref()
        .map_or(SourceBuild::None, source_build);
    let local_build = captured
        .makefile
        .filter(|_| source_build == SourceBuild::Bound)
        .and_then(|makefile| {
            let images = loaded_images(&makefile)?;
            Some(LocalBuild {
                checkout: captured.checkout,
                makefile,
                images,
            })
        });
    let mut settings = options.settings.clone();
    settings.insert("global.imageTag".to_owned(), options.image_tag.to_owned());
    if name.as_str() == "auth-service" {
        crate::values::auth_service(&mut settings, "", options.auth_audience);
    }
    let key = ReleaseKey::new(name.clone(), namespace.clone());
    let contract = optional(&staged.chart.join("ix-local.secrets.yaml"))?.or(captured.contract);
    let secrets = contract.map_or_else(
        || Ok(Vec::new()),
        |contract| crate::credentials::parse(&contract, &key, &namespace),
    )?;
    Ok(Some(DesiredRelease {
        grant: Grant::of(&key).filter(|_| metadata.name == key.name().as_str()),
        key,
        chart_name: metadata.name,
        chart: staged.chart,
        staging: staged.directory,
        layers,
        settings,
        prerequisites: Vec::new(),
        site_path,
        source_build,
        local_build,
        refresh_dependencies,
        source: true,
        provenance: captured.provenance,
        workload_namespace: namespace,
        child_rows: Vec::new(),
        chart_identity: staged.identity,
        secrets,
        pull_secret: false,
        pending_image: None,
        scope: None,
        authority: None,
    }))
}

struct StagedSource {
    chart: PathBuf,
    directory: tempfile::TempDir,
    identity: [u8; 32],
}

fn stage_chart(source: &Path) -> Result<StagedSource, DeployError> {
    let directory =
        tempfile::tempdir().map_err(|_| unavailable("Cannot stage the source chart."))?;
    let chart = directory.path().join("chart");
    fs::create_dir(&chart).map_err(|_| unavailable("Cannot stage the source chart."))?;
    let mut snapshot = Capture {
        remaining_files: MAX_FILES,
        remaining_bytes: MAX_CHART_BYTES,
        digest: Context::new(&SHA256),
    };
    snapshot.directory(source, &chart, Path::new(""), 0)?;
    let mut identity = [0; 32];
    identity.copy_from_slice(snapshot.digest.finish().as_ref());
    Ok(StagedSource {
        chart,
        directory,
        identity,
    })
}

fn optional(path: &Path) -> Result<Option<Vec<u8>>, DeployError> {
    if path.is_file() {
        read_bounded(path).map(Some)
    } else {
        Ok(None)
    }
}

/// Refuse a dependency set that Helm could read from outside the admitted remotes.
#[implements("FR-106-AC-5")]
pub(crate) fn check_repositories(chart: &Path) -> Result<(), DeployError> {
    for dependency in chart_metadata(chart)?.dependencies {
        let host = ["https://", "oci://"]
            .iter()
            .find_map(|scheme| dependency.repository.strip_prefix(scheme))
            .and_then(|rest| rest.split('/').next());
        if host.is_none_or(|host| host.is_empty() || host.contains('@')) {
            return Err(unavailable(
                "A source chart dependency needs an https or oci repository without credentials.",
            ));
        }
    }
    Ok(())
}

/// Capture a chart again after Helm resolved its dependencies in private staging.
#[implements("FR-106-AC-2")]
pub(crate) fn recapture(mut release: DesiredRelease) -> Result<DesiredRelease, DeployError> {
    let staged = stage_chart(&release.chart)?;
    if needs_dependencies(&staged.chart, &chart_metadata(&staged.chart)?)? {
        return Err(unavailable(
            "The chart dependency resolution did not supply every declared dependency.",
        ));
    }
    release.chart = staged.chart;
    release.staging = staged.directory;
    release.chart_identity = staged.identity;
    release.refresh_dependencies = false;
    Ok(release)
}

fn chart_metadata(chart: &Path) -> Result<ChartMetadata, DeployError> {
    let metadata = checked(chart, Path::new("Chart.yaml"))?;
    let metadata: ChartMetadata = yaml_serde::from_slice(&read_bounded(&metadata)?)
        .map_err(|_| invalid("Malformed source Chart.yaml."))?;
    ReleaseName::try_new(&metadata.name)?;
    Ok(metadata)
}

fn effective_namespace(
    override_ns: Option<&Namespace>,
    chart: &ChartMetadata,
) -> Result<Namespace, DeployError> {
    if let Some(namespace) = override_ns {
        return Ok(namespace.clone());
    }
    let declared = chart
        .annotations
        .get("org.agent-ix.namespace")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or("apps");
    Namespace::try_new(declared).map_err(|_| invalid("Invalid chart namespace."))
}

/// Whether a declared dependency has neither a vendored directory nor a matching package.
fn needs_dependencies(chart: &Path, metadata: &ChartMetadata) -> Result<bool, DeployError> {
    if metadata.dependencies.is_empty() {
        return Ok(false);
    }
    let charts = checked(chart, Path::new("charts"))?;
    let bundled = packaged_charts(&charts)?;
    for dependency in &metadata.dependencies {
        ReleaseName::try_new(&dependency.name)?;
        let packaged = bundled.iter().any(|(name, version)| {
            *name == dependency.name && satisfies(&dependency.version, version)
        });
        if !packaged && !checked(&charts, Path::new(&dependency.name))?.is_dir() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Name and version that each packaged dependency declares for itself.
fn packaged_charts(charts: &Path) -> Result<Vec<(String, String)>, DeployError> {
    let failure = || invalid("The packaged chart dependencies are unreadable.");
    let mut packages = Vec::new();
    if !charts.is_dir() {
        return Ok(packages);
    }
    for entry in fs::read_dir(charts).map_err(|_| failure())? {
        let path = entry.map_err(|_| failure())?.path();
        if path.extension().is_some_and(|kind| kind == "tgz") {
            packages.push(crate::image::packaged_chart(&read_bounded(&path)?)?);
        }
    }
    Ok(packages)
}

/// Lock content without the time at which Helm generated it.
fn lock_identity(bytes: &[u8]) -> Result<Vec<u8>, DeployError> {
    let failure = || invalid("Malformed source Chart.lock.");
    let mut lock: BTreeMap<String, serde_json::Value> =
        yaml_serde::from_slice(bytes).map_err(|_| failure())?;
    lock.remove("generated");
    serde_json::to_vec(&lock).map_err(|_| failure())
}

fn required_values(path: &Path) -> Result<Values, DeployError> {
    read_values(path)?.ok_or_else(|| {
        invalid(format!(
            "Required values file {} is absent.",
            path.display()
        ))
    })
}

fn app_overlay(app: &Path, profile: &str) -> Result<Values, DeployError> {
    for name in [
        format!("values-{profile}.yaml"),
        "values-local.yaml".to_owned(),
    ] {
        let path = checked(app, Path::new(&name))?;
        if let Some(values) = read_values(&path)? {
            return Ok(values);
        }
    }
    required_values(&checked(app, Path::new("values.yaml"))?)
}

fn checked(base: &Path, relative: &Path) -> Result<PathBuf, DeployError> {
    let mut path = base.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else {
            return Err(invalid("A chart input escapes the selected source root."));
        };
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(conflict("A chart input follows a symbolic link."));
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(invalid("A chart input cannot be inspected.")),
        }
    }
    Ok(path)
}

struct Capture {
    remaining_files: usize,
    remaining_bytes: u64,
    digest: Context,
}

impl Capture {
    fn directory(
        &mut self,
        from: &Path,
        to: &Path,
        relative: &Path,
        depth: usize,
    ) -> Result<(), DeployError> {
        if depth > MAX_DEPTH {
            return Err(invalid("Source chart exceeds the staging depth limit."));
        }
        let mut entries = fs::read_dir(from)
            .map_err(|_| invalid("Source chart directory is unreadable."))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid("Source chart input is unreadable."))?;
        entries.sort_unstable_by_key(DirEntry::file_name);
        for entry in entries {
            self.remaining_files = self
                .remaining_files
                .checked_sub(1)
                .ok_or_else(|| invalid("Source chart exceeds the staging entry limit."))?;
            let kind = entry
                .file_type()
                .map_err(|_| invalid("Cannot inspect source input."))?;
            let name = entry.file_name();
            let input_path = relative.join(&name);
            let text = input_path
                .to_str()
                .ok_or_else(|| invalid("Source chart paths must be UTF-8."))?;
            let output_path = to.join(&name);
            if kind.is_dir() {
                add_part(&mut self.digest, b"directory");
                add_part(&mut self.digest, text.as_bytes());
                fs::create_dir(&output_path)
                    .map_err(|_| unavailable("Cannot stage the source chart."))?;
                self.directory(&entry.path(), &output_path, &input_path, depth + 1)?;
            } else if kind.is_file() {
                let metadata = entry
                    .metadata()
                    .map_err(|_| invalid("Cannot inspect source input."))?;
                if metadata.len() > MAX_INPUT || metadata.len() > self.remaining_bytes {
                    return Err(invalid("Source chart exceeds the staging byte limit."));
                }
                let bytes = read_bounded(&entry.path())?;
                self.remaining_bytes = self
                    .remaining_bytes
                    .checked_sub(bytes.len() as u64)
                    .ok_or_else(|| invalid("Source chart exceeds the staging byte limit."))?;
                add_part(&mut self.digest, b"file");
                add_part(&mut self.digest, text.as_bytes());
                if text == "Chart.lock" {
                    add_part(&mut self.digest, &lock_identity(&bytes)?);
                } else {
                    add_part(&mut self.digest, &bytes);
                }
                fs::write(&output_path, bytes)
                    .map_err(|_| unavailable("Cannot stage the source chart."))?;
            } else {
                return Err(conflict(
                    "Source charts cannot stage symbolic links or special files.",
                ));
            }
        }
        Ok(())
    }
}
