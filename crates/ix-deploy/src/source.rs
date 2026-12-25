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

use crate::error::{conflict, invalid, unavailable};
use crate::plan::add_part;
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
            let metadata = chart_metadata(app)?;
            let overlay = app_overlay(app, request.options.profile)?;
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
    let metadata = chart_metadata(&chart)?;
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
    let values = required_values(&checked(&chart, Path::new("values.yaml"))?)?;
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
    let refresh_dependencies = options.refresh || needs_dependencies(&chart, &metadata)?;
    if refresh_dependencies && options.offline {
        return Err(unavailable(
            "A source chart requires dependency resolution in offline mode.",
        ));
    }
    let makefile = checked(&checkout, Path::new("Makefile"))?;
    let source_build = makefile.is_file() && has_build_targets(&read_bounded(&makefile)?);
    let staging = tempfile::tempdir().map_err(|_| unavailable("Cannot stage the source chart."))?;
    let staged = staging.path().join("chart");
    fs::create_dir(&staged).map_err(|_| unavailable("Cannot stage the source chart."))?;
    let mut snapshot = Capture {
        remaining_files: MAX_FILES,
        remaining_bytes: MAX_CHART_BYTES,
        digest: Context::new(&SHA256),
    };
    snapshot.directory(&chart, &staged, Path::new(""), 0)?;
    let mut chart_identity = [0; 32];
    chart_identity.copy_from_slice(snapshot.digest.finish().as_ref());
    let mut settings = options.settings.clone();
    settings.insert("global.imageTag".to_owned(), options.image_tag.to_owned());
    if name.as_str() == "auth-service" {
        crate::values::auth_service(&mut settings, "", options.auth_audience);
    }
    let key = ReleaseKey::new(name.clone(), namespace.clone());
    let packaged_contract = staged.join("ix-local.secrets.yaml");
    let contract = if packaged_contract.is_file() {
        packaged_contract
    } else {
        checked(&checkout, Path::new("ix-local.secrets.yaml"))?
    };
    let secrets = if contract.is_file() {
        crate::credentials::parse(&read_bounded(&contract)?, &key, &namespace)?
    } else {
        Vec::new()
    };
    Ok(Some(DesiredRelease {
        key,
        chart: staged,
        staging,
        layers,
        settings,
        prerequisites: Vec::new(),
        site_path,
        source_build,
        refresh_dependencies,
        source: true,
        provenance: chart.display().to_string(),
        workload_namespace: namespace,
        child_rows: Vec::new(),
        chart_identity,
        secrets,
        pull_secret: false,
    }))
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

fn needs_dependencies(chart: &Path, metadata: &ChartMetadata) -> Result<bool, DeployError> {
    for dep in &metadata.dependencies {
        ReleaseName::try_new(&dep.name)?;
        let charts = checked(chart, Path::new("charts"))?;
        let directory = checked(&charts, Path::new(&dep.name))?;
        if directory.is_dir() {
            continue;
        }
        if dep.version.is_empty()
            || !dep
                .version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".+-_".contains(&byte))
        {
            return Ok(true);
        }
        let package = checked(
            &charts,
            Path::new(&format!("{}-{}.tgz", dep.name, dep.version)),
        )?;
        if !package.is_file() {
            return Ok(true);
        }
    }
    Ok(false)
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

fn has_build_targets(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    ["build", "kind-load"].iter().all(|target| {
        text.lines().any(|line| {
            line.split_once(':')
                .is_some_and(|(name, _)| name.trim_end() == *target)
        })
    })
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
                add_part(&mut self.digest, &bytes);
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
