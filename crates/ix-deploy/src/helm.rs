// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped Helm rendering and observations (FR-107, FR-112 and FR-114).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::time::Duration;

use ix_cluster::{CommandRequest, Context, Executor, Program};
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::Deserialize;
use tempfile::NamedTempFile;

use crate::error::{conflict, invalid, unavailable};
use crate::values::strings;
use crate::{DeployError, DeployErrorCode, DesiredRelease, ObjectKey, ReleaseObservation};

const HELM_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESOURCES: usize = 2048;

/// Redacted scope of a locally rendered chart.
pub struct RenderScope {
    objects: BTreeSet<ObjectKey>,
    hooks: BTreeSet<ObjectKey>,
}

impl RenderScope {
    /// All classified objects the render would write.
    #[must_use]
    pub const fn objects(&self) -> &BTreeSet<ObjectKey> {
        &self.objects
    }

    /// Hook objects needing additional live effect admission.
    #[must_use]
    pub const fn hooks(&self) -> &BTreeSet<ObjectKey> {
        &self.hooks
    }
}

/// Native supervised Helm read adapter.
pub struct Helm<'a, E> {
    executor: &'a E,
}

/// An upgrade invocation prepared from the exact chart staged by the planner.
pub struct HelmUpgrade {
    arguments: Vec<OsString>,
    _values: Vec<NamedTempFile>,
}

impl HelmUpgrade {
    /// Native Helm arguments. A provider may execute them only with its guarded API.
    #[must_use]
    pub fn args(&self) -> &[OsString] {
        &self.arguments
    }
}

pub(crate) fn upgrade(release: &DesiredRelease) -> Result<HelmUpgrade, DeployError> {
    if release.requires_dependency_resolution() {
        return Err(unavailable(
            "The staged chart requires a verified dependency resolution.",
        ));
    }
    let mut command = args(["upgrade", "--install", release.key.name().as_str()]);
    command.push(release.chart.as_os_str().to_owned());
    command.extend(options(release));
    command.push(OsString::from("--skip-crds"));
    let values = stage_values(release, &mut command)?;
    Ok(HelmUpgrade {
        arguments: command,
        _values: values,
    })
}

impl<'a, E: Executor> Helm<'a, E> {
    /// Bind Helm reads to the same supervision and cancellation scope as other providers.
    #[must_use]
    pub const fn new(executor: &'a E) -> Self {
        Self { executor }
    }

    /// Render the exact staged chart with no cluster credentials or writes.
    ///
    /// # Errors
    /// Refuses unresolved dependencies, malformed template output and inadmissible targets.
    #[implements(
        "FR-107-AC-4",
        "FR-108-AC-2",
        "FR-112-AC-1",
        "FR-114-AC-2",
        "FR-114-AC-3"
    )]
    pub fn render(&self, release: &DesiredRelease) -> Result<RenderScope, DeployError> {
        if release.requires_dependency_resolution() {
            return Err(unavailable(
                "The staged chart requires a verified dependency resolution.",
            ));
        }
        let mut args = args(["template", release.key.name().as_str()]);
        args.push(release.chart.as_os_str().to_owned());
        let _values = stage_values(release, &mut args)?;
        args.extend(options(release));
        args.push(OsString::from("--include-crds"));
        let mut empty_config = NamedTempFile::new_in(release.staging.path())
            .map_err(|_| unavailable("Cannot stage the render client configuration."))?;
        empty_config
            .write_all(b"apiVersion: v1\nkind: Config\n")
            .map_err(|_| unavailable("Cannot stage the render client configuration."))?;
        let output = self.read(&args, Some(empty_config.path().as_os_str()))?;
        render_scope(release, &output)
    }

    /// Observe the selected namespaced release using the verified client config.
    ///
    /// # Errors
    /// Returns a sanitized provider error when the exact release could not be queried.
    #[implements("FR-109-AC-2", "FR-114-AC-1")]
    pub fn observe(
        &self,
        context: &Context,
        release: &DesiredRelease,
    ) -> Result<ReleaseObservation, DeployError> {
        let pattern = format!("^{}$", release.key.name().as_str());
        let mut args = args([
            "list", "--all", "--max", "2", "--output", "json", "--filter", &pattern,
        ]);
        args.extend(options(release));
        args.extend([
            OsString::from("--kube-context"),
            OsString::from(context.name()),
        ]);
        let output = self.read(&args, Some(context.kubeconfig().as_os_str()))?;
        let rows: Vec<ListRow> = serde_json::from_slice(&output).map_err(|_| {
            DeployError::new(
                DeployErrorCode::Indeterminate,
                "Helm returned an invalid release observation.",
            )
        })?;
        match rows.as_slice() {
            [] => Ok(ReleaseObservation::Absent),
            [row]
                if row.name == release.key.name().as_str()
                    && row.namespace == release.key.namespace().as_str()
                    && row.status == "deployed" =>
            {
                Ok(ReleaseObservation::Deployed {
                    revision: row.revision.parse().map_err(|_| {
                        DeployError::new(
                            DeployErrorCode::Indeterminate,
                            "Helm release revision is invalid.",
                        )
                    })?,
                    intent: None,
                    ready: false,
                })
            }
            _ => Ok(ReleaseObservation::Unknown),
        }
    }

    fn read(&self, args: &[OsString], config: Option<&OsStr>) -> Result<Vec<u8>, DeployError> {
        let output = self
            .executor
            .execute(CommandRequest {
                program: Program::Helm,
                args,
                input: &[],
                docker_host: None,
                kubeconfig: config,
                timeout: HELM_TIMEOUT,
            })
            .map_err(|_| {
                DeployError::new(
                    DeployErrorCode::Provider,
                    "The supervised Helm read failed.",
                )
            })?;
        if output.code != Some(0) {
            return Err(DeployError::new(
                DeployErrorCode::Provider,
                "Helm refused the chart or release query.",
            ));
        }
        Ok(output.stdout)
    }
}

fn options(release: &DesiredRelease) -> Vec<OsString> {
    let state = release.staging.path();
    let dirs = ["registry.json", "repositories.yaml", "repositories"];
    let flags = [
        "--registry-config",
        "--repository-config",
        "--repository-cache",
    ];
    let mut args = args(["--namespace", release.key.namespace().as_str()]);
    for (flag, name) in flags.into_iter().zip(dirs) {
        args.push(OsString::from(flag));
        args.push(state.join(name).into_os_string());
    }
    args
}

fn stage_values(
    release: &DesiredRelease,
    args: &mut Vec<OsString>,
) -> Result<Vec<NamedTempFile>, DeployError> {
    let mut files = Vec::new();
    for layer in &release.layers {
        let mut values = NamedTempFile::new_in(release.staging.path())
            .map_err(|_| unavailable("Cannot stage Helm values."))?;
        values
            .write_all(&layer.yaml()?)
            .map_err(|_| unavailable("Cannot stage Helm values."))?;
        args.push(OsString::from("--values"));
        args.push(values.path().as_os_str().to_owned());
        files.push(values);
    }
    args.extend(strings(&release.settings)?.into_iter().map(OsString::from));
    Ok(files)
}

#[derive(Deserialize)]
struct ListRow {
    name: String,
    namespace: String,
    revision: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestObject {
    api_version: String,
    kind: String,
    metadata: Metadata,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    namespace: Option<String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

fn render_scope(release: &DesiredRelease, rendered: &[u8]) -> Result<RenderScope, DeployError> {
    let mut objects = BTreeSet::new();
    let mut hooks = BTreeSet::new();
    for (index, doc) in yaml_serde::Deserializer::from_slice(rendered).enumerate() {
        if index == MAX_RESOURCES {
            return Err(invalid("A Helm chart exceeds the rendered resource limit."));
        }
        let object = Option::<ManifestObject>::deserialize(doc)
            .map_err(|_| invalid("Helm rendered an invalid Kubernetes object."))?;
        let Some(object) = object else { continue };
        let namespace = match object.metadata.namespace {
            Some(namespace) => Namespace::try_new(&namespace)
                .map_err(|_| invalid("Invalid rendered Kubernetes namespace."))?,
            None => release.key.namespace().clone(),
        };
        if namespace != release.workload_namespace {
            return Err(conflict(
                "A rendered object is outside the admitted workload namespace.",
            ));
        }
        let key = ObjectKey::try_new(
            &object.api_version,
            &object.kind,
            namespace,
            &object.metadata.name,
        )?;
        if object.metadata.annotations.contains_key("helm.sh/hook") {
            hooks.insert(key.clone());
        }
        if !objects.insert(key) {
            return Err(conflict(
                "A chart renders multiple objects with the same identity.",
            ));
        }
    }
    Ok(RenderScope { objects, hooks })
}

fn args<const N: usize>(args: [&str; N]) -> Vec<OsString> {
    args.into_iter().map(OsString::from).collect()
}
