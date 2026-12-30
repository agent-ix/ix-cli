// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped Helm rendering and observations (FR-107, FR-112 and FR-114).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write as _;
use std::time::Duration;

use ix_cluster::{CommandRequest, Context, ErrorCode, Executor, KubernetesApi, Program};
use ix_trace_rs::implements;
use serde::Deserialize;
use tempfile::NamedTempFile;

use crate::error::unavailable;
use crate::grant::Grant;
use crate::kube::{Capabilities, Kube};
use crate::revision;
use crate::values::strings;
use crate::{
    Change, DeployError, DeployErrorCode, DesiredRelease, Plan, Preview, ReleaseKey, RenderMode,
    RenderScope,
};

const HELM_TIMEOUT: Duration = Duration::from_secs(30);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(120);
/// A login store without a credential. Helm looks for a `docker-credential-*`
/// helper on `PATH` when its store has no entry, so this names one reserved host.
const LOGIN_STORE: &str = r#"{"auths":{"registry.invalid":{}}}"#;
/// Every release state. Helm 3 lists only some by default and Helm 4 has no `--all`.
const EVERY_STATE: [&str; 6] = [
    "--deployed",
    "--failed",
    "--pending",
    "--superseded",
    "--uninstalled",
    "--uninstalling",
];

/// Read-only deployment command selection.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum PreviewMode {
    /// Describe selected inputs without comparing releases.
    Plan,
    /// Compare exact staged content against the observed Helm revision.
    Diff,
    /// Validate chart effects in the observed install or upgrade context.
    DryRun,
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

pub(crate) fn upgrade(release: &DesiredRelease, context: &str) -> Result<HelmUpgrade, DeployError> {
    check_dependencies(release)?;
    let mut command = args(["upgrade", "--install", release.key.name().as_str()]);
    command.push(release.chart.as_os_str().to_owned());
    command.extend(options(release)?);
    command.extend(args(["--kube-context", context, "--skip-crds"]));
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

    /// Resolve missing or refreshed source dependencies in private staging.
    ///
    /// Helm receives invocation-owned registry and repository configuration without a credential.
    ///
    /// # Errors
    /// Refuses other repository kinds and an incomplete resolution.
    #[implements("FR-106-AC-2", "FR-106-AC-5")]
    pub fn resolve_dependencies(&self, plan: Plan) -> Result<Plan, DeployError> {
        plan.map_releases(|release| {
            if !release.requires_dependency_resolution() {
                return Ok(release);
            }
            crate::source::check_repositories(&release.chart)?;
            let mut command = args(["dependency", "update"]);
            command.push(release.chart.as_os_str().to_owned());
            command.extend(registry_options(&release)?);
            let config = client_configuration(&release)?;
            self.run(&command, config.path().as_os_str(), RESOLVE_TIMEOUT)?;
            crate::source::recapture(release)
        })
    }

    /// Produce the host's redacted preview through the read-only Helm boundary.
    ///
    /// # Errors
    /// Rejects an invalid planned render, or preserves interruptions and unknown dry-run modes.
    #[implements(
        "FR-107-AC-1",
        "FR-107-AC-3",
        "FR-114-AC-1",
        "FR-114-AC-2",
        "FR-114-AC-3"
    )]
    pub fn preview(
        &self,
        context: &Context,
        plan: Plan,
        mode: PreviewMode,
    ) -> Result<Vec<Preview>, DeployError> {
        let (plan, changes) = self.prepare(context, plan, mode, None)?;
        plan.preview((mode != PreviewMode::Plan).then_some(&changes))
    }

    /// Preview the plan using discovery from the same verified context as apply.
    ///
    /// `open_api` runs only when a selected release needs that discovery.
    ///
    /// # Errors
    /// Refuses unavailable discovery when a selected chart requires it.
    #[implements("FR-19491-AC-5", "FR-114-AC-5")]
    pub fn preview_verified<F: From<DeployError>>(
        &self,
        context: &Context,
        open_api: impl FnOnce() -> Result<Box<dyn KubernetesApi>, F>,
        plan: Plan,
        mode: PreviewMode,
    ) -> Result<Vec<Preview>, F> {
        let api = plan
            .releases()
            .iter()
            .any(|release| release.grant == Some(Grant::OpenShell))
            .then(open_api)
            .transpose()?;
        let capabilities = api
            .as_deref()
            .map(|api| Kube::new(api).capabilities())
            .transpose()?;
        let (plan, changes) = self.prepare(context, plan, mode, capabilities.as_ref())?;
        Ok(plan.preview((mode != PreviewMode::Plan).then_some(&changes))?)
    }

    /// Bind the render that an apply must produce in the live cluster to each release.
    ///
    /// A chart sees the version and the kinds of that cluster, as it does during the apply.
    ///
    /// # Errors
    /// Refuses an unreadable cluster and an inadmissible render.
    #[implements("FR-112-AC-1", "FR-160-AC-5")]
    pub fn prepare_apply(&self, api: &dyn KubernetesApi, plan: Plan) -> Result<Plan, DeployError> {
        let kube = Kube::new(api);
        let capabilities = kube.capabilities()?;
        let mut scopes = BTreeMap::new();
        for release in plan.releases() {
            let storage = revision::secret_key(release.key(), 1)?.collection();
            let recorded = kube.list(&storage, Some(&revision::selector(release.key())));
            // The apply reads the list again and reports a release that it cannot read.
            let mode = if recorded.is_ok_and(|recorded| recorded.is_empty()) {
                RenderMode::Install
            } else {
                RenderMode::Upgrade
            };
            scopes.insert(
                release.key().clone(),
                self.render_for(release, mode, Some(&capabilities))?,
            );
        }
        plan.bind_renders(scopes)
    }

    /// Bind a classified render to each release that the observed state lets Helm render.
    #[implements("FR-112-AC-1", "FR-114-AC-1")]
    fn prepare(
        &self,
        context: &Context,
        plan: Plan,
        mode: PreviewMode,
        capabilities: Option<&Capabilities>,
    ) -> Result<(Plan, BTreeMap<ReleaseKey, Change>), DeployError> {
        let mut scopes = BTreeMap::new();
        let mut changes = BTreeMap::new();
        for release in plan.releases() {
            if mode == PreviewMode::Plan {
                if release.pending_image.is_some() {
                    scopes.insert(
                        release.key().clone(),
                        self.render_for(release, RenderMode::Install, capabilities)?,
                    );
                }
                continue;
            }
            let state =
                optional_evidence(self.observe(context, release))?.unwrap_or(Listed::Unknown);
            let (scope, change) = match state {
                Listed::Absent => (
                    self.render_for(release, RenderMode::Install, capabilities)?,
                    Change::Install,
                ),
                Listed::Deployed(revision) => {
                    let scope = self.render_for(release, RenderMode::Upgrade, capabilities)?;
                    let change = if mode == PreviewMode::Diff {
                        match optional_evidence(self.stored(context, release, revision))? {
                            Some(observed) if scope.same_effective_content(&observed) => {
                                Change::Unchanged
                            }
                            Some(_) => Change::Upgrade,
                            None => Change::Indeterminate,
                        }
                    } else {
                        Change::Upgrade
                    };
                    (scope, change)
                }
                Listed::Unknown if mode == PreviewMode::Diff => {
                    changes.insert(release.key().clone(), Change::Indeterminate);
                    continue;
                }
                Listed::Unknown => {
                    return Err(DeployError::new(
                        DeployErrorCode::Indeterminate,
                        "Cannot validate an install or upgrade without observing the selected Helm release.",
                    ));
                }
            };
            scopes.insert(release.key().clone(), scope);
            changes.insert(release.key().clone(), change);
        }
        Ok((plan.bind_renders(scopes)?, changes))
    }

    /// Render the staged chart in the selected release context with no credentials or writes.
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
    pub fn render(
        &self,
        release: &DesiredRelease,
        mode: RenderMode,
    ) -> Result<RenderScope, DeployError> {
        self.render_for(release, mode, None)
    }

    #[implements("FR-19491-AC-5")]
    fn render_for(
        &self,
        release: &DesiredRelease,
        mode: RenderMode,
        capabilities: Option<&Capabilities>,
    ) -> Result<RenderScope, DeployError> {
        check_dependencies(release)?;
        if release.grant == Some(Grant::OpenShell)
            && !capabilities.is_some_and(|caps| {
                [
                    "agents.x-k8s.io/v1beta1/Sandbox",
                    "agents.x-k8s.io/v1alpha1/Sandbox",
                ]
                .iter()
                .any(|kind| caps.apis.contains(*kind))
            })
        {
            return Err(unavailable(
                "The selected Kubernetes cluster does not expose the required Agent Sandbox API.",
            ));
        }
        let mut args = args(["template", release.key.name().as_str()]);
        args.push(release.chart.as_os_str().to_owned());
        let _values = stage_values(release, &mut args)?;
        args.extend(options(release)?);
        args.push(OsString::from("--include-crds"));
        if mode == RenderMode::Upgrade {
            args.push(OsString::from("--is-upgrade"));
        }
        if let Some(capabilities) = capabilities {
            args.extend(["--kube-version", &capabilities.version].map(OsString::from));
            for api in &capabilities.apis {
                args.extend(["--api-versions", api].map(OsString::from));
            }
        }
        let config = client_configuration(release)?;
        let output = self.read(&args, config.path().as_os_str())?;
        let mut scope = RenderScope::new(release.binding(), mode);
        scope.collect(&output)?;
        scope.require_whole_profile()?;
        Ok(scope)
    }

    #[implements("FR-109-AC-2", "FR-114-AC-1", "FR-114-AC-4")]
    fn observe(&self, context: &Context, release: &DesiredRelease) -> Result<Listed, DeployError> {
        let pattern = format!("^{}$", release.key.name().as_str());
        let mut command = args([
            "list", "--max", "2", "--output", "json", "--filter", &pattern,
        ]);
        command.extend(args(EVERY_STATE));
        command.extend(bound_options(context, release)?);
        let output = self.read(&command, context.kubeconfig().as_os_str())?;
        let rows: Vec<ListRow> = serde_json::from_slice(&output).map_err(|_| {
            DeployError::new(
                DeployErrorCode::Indeterminate,
                "Helm returned an invalid release observation.",
            )
        })?;
        match rows.as_slice() {
            [] => Ok(Listed::Absent),
            [row]
                if row.name == release.key.name().as_str()
                    && row.namespace == release.key.namespace().as_str()
                    && row.status == "deployed" =>
            {
                Ok(row
                    .revision
                    .parse::<u64>()
                    .ok()
                    .filter(|revision| *revision > 0)
                    .map_or(Listed::Unknown, Listed::Deployed))
            }
            _ => Ok(Listed::Unknown),
        }
    }

    fn stored(
        &self,
        context: &Context,
        release: &DesiredRelease,
        revision: u64,
    ) -> Result<RenderScope, DeployError> {
        let mut scope = RenderScope::new(release.binding(), RenderMode::Upgrade);
        let revision = revision.to_string();
        for kind in ["manifest", "hooks"] {
            let mut command = args([
                "get",
                kind,
                release.key.name().as_str(),
                "--revision",
                &revision,
            ]);
            command.extend(bound_options(context, release)?);
            let output = self.read(&command, context.kubeconfig().as_os_str())?;
            scope.collect(&output)?;
        }
        Ok(scope)
    }

    fn read(&self, args: &[OsString], config: &OsStr) -> Result<Vec<u8>, DeployError> {
        self.run(args, config, HELM_TIMEOUT)
    }

    fn run(
        &self,
        args: &[OsString],
        config: &OsStr,
        timeout: Duration,
    ) -> Result<Vec<u8>, DeployError> {
        let output = self
            .executor
            .execute(CommandRequest {
                program: Program::Helm,
                args,
                input: &[],
                docker_host: None,
                kubeconfig: Some(config),
                timeout,
            })
            .map_err(|error| {
                if error.code() == ErrorCode::Interrupted {
                    DeployError::new(
                        DeployErrorCode::Interrupted,
                        "The Helm observation was interrupted.",
                    )
                } else {
                    DeployError::new(
                        DeployErrorCode::Provider,
                        "The supervised Helm read failed.",
                    )
                }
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

fn optional_evidence<T>(result: Result<T, DeployError>) -> Result<Option<T>, DeployError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.code() == DeployErrorCode::Interrupted => Err(error),
        Err(_) => Ok(None),
    }
}

fn check_dependencies(release: &DesiredRelease) -> Result<(), DeployError> {
    if release.requires_dependency_resolution() {
        Err(unavailable(
            "The staged chart requires a verified dependency resolution.",
        ))
    } else {
        Ok(())
    }
}

fn bound_options(
    context: &Context,
    release: &DesiredRelease,
) -> Result<Vec<OsString>, DeployError> {
    let mut arguments = options(release)?;
    arguments.extend(args(["--kube-context", context.name()]));
    Ok(arguments)
}

/// A client configuration that names no cluster.
fn client_configuration(release: &DesiredRelease) -> Result<NamedTempFile, DeployError> {
    let failure = || unavailable("Cannot stage the Helm client configuration.");
    let mut config = NamedTempFile::new_in(release.staging.path()).map_err(|_| failure())?;
    config
        .write_all(b"apiVersion: v1\nkind: Config\n")
        .map_err(|_| failure())?;
    Ok(config)
}

fn options(release: &DesiredRelease) -> Result<Vec<OsString>, DeployError> {
    let mut args = args(["--namespace", release.key.namespace().as_str()]);
    args.extend(registry_options(release)?);
    Ok(args)
}

/// Point Helm at invocation-owned registry state that holds no credential.
#[implements("FR-106-AC-5")]
fn registry_options(release: &DesiredRelease) -> Result<Vec<OsString>, DeployError> {
    const STORE: &str = "registry.json";
    let state = release.staging.path();
    fs::write(state.join(STORE), LOGIN_STORE)
        .map_err(|_| unavailable("Cannot stage the Helm registry configuration."))?;
    let mut args = Vec::new();
    for (flag, name) in [
        ("--registry-config", STORE),
        ("--repository-config", "repositories.yaml"),
        ("--repository-cache", "repositories"),
    ] {
        args.push(OsString::from(flag));
        args.push(state.join(name).into_os_string());
    }
    Ok(args)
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

/// What `helm list` states about one release.
enum Listed {
    Absent,
    Deployed(u64),
    Unknown,
}

#[derive(Deserialize)]
struct ListRow {
    name: String,
    namespace: String,
    revision: String,
    status: String,
}

fn args<const N: usize>(args: [&str; N]) -> Vec<OsString> {
    args.into_iter().map(OsString::from).collect()
}
