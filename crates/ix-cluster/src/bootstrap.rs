// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Ordered, observation-led kind bootstrapping (FR-066 and FR-067).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bootstrap_images::Workloads;
use crate::certificates::{INGRESS, WILDCARD, desired_sans};
use crate::cluster::{Instance, PROVIDER_LIMIT, argv, changed, malformed, nap, time_left};
use crate::{
    Cluster, Context, DeploymentGuard, Error, ErrorCode, Executor, HostPorts, MemberOutcome, Power,
    Program, Target, status,
};

const CA: &[u8] = include_bytes!("../assets/ca.yaml");
const ACCESS: &[u8] = include_bytes!("../assets/access.yaml");
const WEBHOOK_PROBE: &[u8] = include_bytes!("../assets/webhook-probe.yaml");

struct OfflineEvidence {
    instance: Instance,
    context: Context,
}

/// Resolve the registry credential capability from the host's bound settings and secret store.
pub trait CredentialBroker {
    /// Opaque reference carried by the owning deployment provider.
    type Credential;

    /// Resolve or request a new credential once for this init invocation.
    ///
    /// # Errors
    /// Returns a typed missing, refused or interrupted credential outcome.
    fn resolve(&mut self, reconfigure: bool) -> Result<Self::Credential, Error>;
}

/// Deployment and identity composition required by the init route.
pub trait BootstrapServices<C: CredentialBroker> {
    /// A prevalidated deployment plan bound to this invocation.
    type Plan;

    /// Check all prerequisites before cluster effects and resolve exact releases.
    /// For offline plans, confirm the images are present in the target and
    /// resolve charts and other required artifacts from admitted local sources.
    ///
    /// # Errors
    /// Returns a failure when a provider, required artifact, credential or selected release is unusable.
    fn preflight(
        &mut self,
        target: &Target,
        request: &BootstrapRequest,
        credential: Option<C::Credential>,
    ) -> Result<Self::Plan, Error>;

    /// Reconcile the selected service releases, retaining confirmed matching work.
    ///
    /// The guard borrows the exclusion that init holds, so a provider must not acquire
    /// another one.
    ///
    /// # Errors
    /// Returns a typed planning, rollout, or interrupted outcome.
    fn deploy_defaults(
        &mut self,
        plan: &Self::Plan,
        guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error>;

    /// Reconcile the dedicated identity release and observe its readiness.
    ///
    /// # Errors
    /// Returns a typed deployment, readiness or interruption error.
    fn deploy_identity(
        &mut self,
        plan: &Self::Plan,
        guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error>;

    /// Run the explicit in-pod seed and observe its outcome before reporting success.
    ///
    /// # Errors
    /// Returns a typed seed, incomplete publication or interruption error.
    fn seed_admin(&mut self, plan: &Self::Plan, context: &Context) -> Result<(), Error>;
}

/// Injected providers required for initialization.
pub struct BootstrapCapabilities<'a, C, S> {
    /// Bound credential authority.
    pub credentials: &'a mut C,
    /// Deployment and identity capabilities.
    pub services: &'a mut S,
}

/// Bootstrap options and default release selection from the shared settings snapshot.
pub struct BootstrapRequest {
    /// Required tags when there is no include override.
    pub default_tags: Vec<String>,
    /// Exact catalog selections or provider-recognized names to append.
    pub extra_apps: Vec<String>,
    /// Names to exclude after resolving and deduplicating.
    pub skip_apps: Vec<String>,
    /// Override the default required tags for this invocation.
    pub include_tag: Option<String>,
    /// Exclude entries with this tag.
    pub exclude_tag: Option<String>,
    /// Bind a new credential through the configured backend.
    pub reconfigure_credentials: bool,
    /// Skip the dedicated auth deployment and seed.
    pub skip_auth: bool,
    /// Refuse remote network and unprovided artifacts.
    pub offline: bool,
}

impl Default for BootstrapRequest {
    fn default() -> Self {
        Self {
            default_tags: vec!["ix-core".into()],
            extra_apps: Vec::new(),
            skip_apps: Vec::new(),
            include_tag: None,
            exclude_tag: None,
            reconfigure_credentials: false,
            skip_auth: false,
            offline: false,
        }
    }
}

/// A catalog entry view shared by bootstrap selection and the deployment adapter.
pub trait CatalogEntry {
    /// Canonical resolved deployable name.
    fn name(&self) -> &str;
    /// Tag set advertised by the catalog.
    fn tags(&self) -> &[String];
    /// Whether the entry is marked as an application.
    fn is_app(&self) -> bool;
}

impl BootstrapRequest {
    /// Select the normal default release list, in deterministic legacy order.
    ///
    /// # Errors
    /// Returns an invalid configuration if an extra app cannot be resolved.
    #[implements("FR-067-AC-1", "FR-067-AC-3")]
    pub fn select_default_apps<'a, T: CatalogEntry>(
        &self,
        catalog: &'a [T],
        resolve_extra: impl Fn(&str) -> Option<&'a T>,
    ) -> Result<Vec<&'a T>, Error> {
        let required = self
            .include_tag
            .as_ref()
            .map_or(self.default_tags.as_slice(), std::slice::from_ref);
        let mut candidates: Vec<_> = catalog
            .iter()
            .filter(|app| app.is_app() && required.iter().all(|tag| app.tags().contains(tag)))
            .collect();
        for extra in &self.extra_apps {
            candidates.push(resolve_extra(extra).ok_or_else(|| {
                Error::new(
                    ErrorCode::Invalid,
                    "cluster.extraApps contains an unknown deployable.",
                )
            })?);
        }
        let mut names = BTreeSet::new();
        candidates.retain(|app| {
            let name = app.name();
            names.insert(name)
                && (self.skip_auth || name != "auth")
                && !self.skip_apps.iter().any(|skip| skip == name)
                && self
                    .exclude_tag
                    .as_ref()
                    .is_none_or(|tag| !app.tags().contains(tag))
        });
        Ok(candidates)
    }
}

/// Immutable cluster bootstrap bind mount.
#[derive(Debug, PartialEq, Eq)]
pub struct Mount {
    path: PathBuf,
    create: bool,
}

impl Mount {
    /// Admit an absolute local bind mount from the profile catalog.
    ///
    /// # Errors
    /// Returns invalid for a relative, undecodable or non-normal host path.
    pub fn try_new(path: PathBuf, create: bool) -> Result<Self, Error> {
        if path.to_str().is_none()
            || !path.is_absolute()
            || path.parent().is_none()
            || path.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
        {
            return Err(Error::new(
                ErrorCode::Invalid,
                "A kind bind source must be an absolute, normalized UTF-8 path.",
            ));
        }
        Ok(Self { path, create })
    }
}

/// One pinned Kubernetes manifest source.
pub struct ManifestSource(Source);

enum Source {
    Remote(String),
    Local(PathBuf),
}

impl ManifestSource {
    /// Construct the pinned cert-manager release source.
    ///
    /// # Errors
    /// Returns invalid for a version outside the shipped release tag format.
    pub fn cert_manager(version: &str) -> Result<Self, Error> {
        version_source(
            "https://github.com/jetstack/cert-manager/releases/download/",
            version,
            "cert-manager.yaml",
        )
    }

    /// Construct the pinned ingress-nginx release source.
    ///
    /// # Errors
    /// Returns invalid for a version outside the shipped release tag format.
    pub fn ingress_nginx(version: &str) -> Result<Self, Error> {
        version_source(
            "https://raw.githubusercontent.com/kubernetes/ingress-nginx/controller-",
            version,
            "deploy/static/provider/kind/deploy.yaml",
        )
    }

    /// Use a pinned local file previously admitted by the host.
    #[must_use]
    pub const fn admitted_local(path: PathBuf) -> Self {
        Self(Source::Local(path))
    }

    fn input(&self, offline: bool) -> Result<ManifestInput, Error> {
        match &self.0 {
            Source::Remote(url) if !offline => Ok(ManifestInput::Remote(url.into())),
            Source::Local(path) if path.is_absolute() && path.is_file() => {
                let mut bytes = Vec::new();
                let limit = 8 * 1024 * 1024;
                fs::File::open(path)
                    .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
                    .map_err(|_| unavailable_manifest())?;
                if bytes.len() as u64 > limit {
                    return Err(unavailable_manifest());
                }
                Ok(ManifestInput::Local(bytes))
            }
            _ => Err(unavailable_manifest()),
        }
    }
}

enum ManifestInput {
    Remote(OsString),
    Local(Vec<u8>),
}

fn unavailable_manifest() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "A required pinned Kubernetes manifest is unavailable locally.",
    )
}

fn version_source(base: &str, version: &str, suffix: &str) -> Result<ManifestSource, Error> {
    let valid = version.strip_prefix('v').is_some_and(|plain| {
        let parts = plain.split('.').collect::<Vec<_>>();
        parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    });
    if valid {
        Ok(ManifestSource(Source::Remote(format!(
            "{base}{version}/{suffix}"
        ))))
    } else {
        Err(Error::new(
            ErrorCode::Invalid,
            "Expected a pinned Kubernetes provider version (vMAJOR.MINOR.PATCH).",
        ))
    }
}

/// Pre-resolved kind infrastructure settings.
pub struct BootstrapConfig {
    /// Directory that marks a new cluster as the owner of its host data and site values.
    pub data_root: Option<PathBuf>,
    /// Admitted host path bindings.
    pub mounts: Vec<Mount>,
    /// Validated LAN suffixes.
    pub hosts: Vec<String>,
    /// Host ports of a newly created cluster.
    pub ports: HostPorts,
    /// Pinned cert-manager source.
    pub cert_manager: ManifestSource,
    /// Pinned ingress-nginx kind source.
    pub ingress: ManifestSource,
    /// Deadline for each cert-manager deployment rollout.
    pub cert_manager_timeout: Duration,
    /// Deadline for each ingress readiness wait.
    pub ingress_timeout: Duration,
    /// Total leaf issuance wait.
    pub certificate_timeout: Duration,
}

/// Distinct bootstrap stages presented through the host progress interface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Check required capabilities and admitted artifacts.
    Preflight,
    /// Adopt or create kind, export the client context and await the API.
    Kind,
    /// Reconcile the cert-manager deployment set.
    CertManager,
    /// Reconcile local issuers and CA.
    Issuers,
    /// Reconcile ingress controller and admission setup.
    Ingress,
    /// Reconcile the default workload wildcard certificate.
    Wildcard,
    /// Reconcile ingress TLS and controller settings.
    IngressTls,
    /// Observe both issued certificates.
    WaitCertificates,
    /// Reconcile namespaces and narrow bootstrap access.
    Access,
    /// Observe the node address used for DNS guidance.
    Dns,
    /// Reconcile the normal release selection.
    Releases,
    /// Deploy and observe dedicated identity.
    Identity,
    /// Invoke the explicit administrator seed.
    Administrator,
}

const PHASES: [Phase; 13] = [
    Phase::Preflight,
    Phase::Kind,
    Phase::CertManager,
    Phase::Issuers,
    Phase::Ingress,
    Phase::Wildcard,
    Phase::IngressTls,
    Phase::WaitCertificates,
    Phase::Access,
    Phase::Dns,
    Phase::Releases,
    Phase::Identity,
    Phase::Administrator,
];

/// Status for one stage, independent of terminal rendering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhaseResult {
    /// Running now.
    Running,
    /// Confirmed complete.
    Completed,
    /// Failed with an observed error.
    Failed,
    /// Deliberately not attempted.
    Skipped,
    /// Cancelled while running, with effects potentially committed.
    Interrupted,
}

/// A stage transition for the host renderer.
#[derive(Debug)]
pub struct InitProgress {
    /// Stage being reported.
    pub phase: Phase,
    /// Stage status.
    pub result: PhaseResult,
}

/// Final bootstrap guidance derived from observed state.
#[derive(Clone, Debug)]
pub struct InitReport {
    /// Node address for the operator's DNS configuration.
    pub node_ip: Option<IpAddr>,
    /// Whether to show the scoped kubeconfig handoff.
    pub scoped_handoff: bool,
    /// Ports of a cluster that this init created, absent when it adopted one.
    pub published: Option<HostPorts>,
}

impl<E: Executor> Cluster<'_, E> {
    /// Converge the selected cluster and send the bootstrap phases and completed report.
    ///
    /// # Errors
    /// Returns the same error as [`Self::init`].
    pub fn init_with_events<C: CredentialBroker, S: BootstrapServices<C>>(
        &self,
        request: &BootstrapRequest,
        config: &BootstrapConfig,
        capabilities: BootstrapCapabilities<'_, C, S>,
        events: &mut impl ix_lifecycle::EventSink<crate::ClusterEvent>,
    ) -> Result<InitReport, Error> {
        let result = self.init(request, config, capabilities, |phase| {
            events.emit(crate::ClusterEvent::Phase(phase));
        });
        events.emit(crate::ClusterEvent::Finished(
            crate::ClusterCompletion::Init(result.as_ref().cloned().map_err(Error::code)),
        ));
        result
    }

    /// Converge the selected cluster, then its admitted releases and optional bootstrap identity.
    ///
    /// # Errors
    /// Returns the first failed stage and leaves completed provider effects available for retry.
    #[implements(
        "FR-066-AC-1",
        "FR-066-AC-2",
        "FR-066-AC-3",
        "FR-066-AC-4",
        "FR-066-AC-5",
        "FR-066-AC-6",
        "FR-067-AC-3",
        "FR-067-AC-4",
        "FR-109-AC-1"
    )]
    pub fn init<C: CredentialBroker, S: BootstrapServices<C>>(
        &self,
        request: &BootstrapRequest,
        config: &BootstrapConfig,
        capabilities: BootstrapCapabilities<'_, C, S>,
        mut observer: impl FnMut(InitProgress),
    ) -> Result<InitReport, Error> {
        let sans = desired_sans(&config.hosts)?;
        let BootstrapCapabilities {
            credentials,
            services,
        } = capabilities;
        let lease = self.lease()?;
        let mut progress = Progress(&mut observer);
        let (manager, ingress, offline_evidence, plan) = progress.run(Phase::Preflight, || {
            let manager = config.cert_manager.input(request.offline)?;
            let ingress = config.ingress.input(request.offline)?;
            self.verify_deadlines(config)?;
            self.executor.check_cancelled()?;
            let offline_evidence = if request.offline {
                Some(self.verify_offline_images(&manager, &ingress)?)
            } else {
                None
            };
            self.provider(Program::Kind, &argv(["version"]), &[], PROVIDER_LIMIT)?;
            self.provider(
                Program::Kubectl,
                &argv(["version", "--client", "-o", "json"]),
                &[],
                PROVIDER_LIMIT,
            )?;
            let credential = if request.offline && !request.reconfigure_credentials {
                None
            } else {
                Some(credentials.resolve(request.reconfigure_credentials)?)
            };
            let plan = services.preflight(&self.target, request, credential)?;
            Ok((manager, ingress, offline_evidence, plan))
        })?;
        let (context, created) =
            progress.run(Phase::Kind, || self.init_kind(config, offline_evidence))?;
        progress.run(Phase::CertManager, || {
            self.install_manager(&context, manager, config.cert_manager_timeout)
        })?;
        progress.run(Phase::Issuers, || self.install_issuers(&context))?;
        progress.run(Phase::Ingress, || {
            self.install_ingress(&context, ingress, config.ingress_timeout)
        })?;
        progress.run(Phase::Wildcard, || {
            self.apply_leaf(&context, WILDCARD, &sans)
        })?;
        progress.run(Phase::IngressTls, || {
            self.apply_leaf(&context, INGRESS, &sans)?;
            self.configure_ingress(&context, config.ingress_timeout)
        })?;
        progress.run(Phase::WaitCertificates, || {
            self.wait_leaves(&context, &sans, config.certificate_timeout)
        })?;
        progress.run(Phase::Access, || self.apply(&context, ACCESS))?;
        let node_ip = progress.run(Phase::Dns, || {
            let nodes = self.kube(
                &context,
                &argv(["get", "nodes", "-o", "json"]),
                &[],
                PROVIDER_LIMIT,
            )?;
            status::internal_ip(&nodes)
        })?;
        let bound = progress.run(Phase::Releases, || {
            self.executor.check_cancelled()?;
            let bound = self.deployment_context()?;
            if !bound.context().same_authority(&context) {
                return Err(changed());
            }
            services.deploy_defaults(&plan, &self.lend_guard(&lease, &bound)?)?;
            Ok(bound)
        })?;
        if request.skip_auth {
            progress.emit(Phase::Identity, PhaseResult::Skipped);
            progress.emit(Phase::Administrator, PhaseResult::Skipped);
        } else {
            progress.run(Phase::Identity, || {
                self.executor.check_cancelled()?;
                services.deploy_identity(&plan, &self.lend_guard(&lease, &bound)?)
            })?;
            progress.run(Phase::Administrator, || {
                self.executor.check_cancelled()?;
                services.seed_admin(&plan, bound.context())
            })?;
        }
        Ok(InitReport {
            node_ip,
            scoped_handoff: !request.skip_auth,
            published: created.then_some(config.ports),
        })
    }

    fn verify_deadlines(&self, config: &BootstrapConfig) -> Result<(), Error> {
        let representable = |timeout: &Duration| {
            !timeout.is_zero() && self.executor.now().checked_add(*timeout).is_some()
        };
        let deadlines = [
            config.cert_manager_timeout,
            config.ingress_timeout,
            config.certificate_timeout,
        ];
        if deadlines.iter().all(representable) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::Invalid,
                "Bootstrap deadlines must be positive.",
            ))
        }
    }

    #[implements("FR-066-AC-6")]
    fn verify_offline_images(
        &self,
        manager: &ManifestInput,
        ingress: &ManifestInput,
    ) -> Result<OfflineEvidence, Error> {
        let (ManifestInput::Local(manager), ManifestInput::Local(ingress)) = (manager, ingress)
        else {
            return Err(unavailable_manifest());
        };
        let instance = self.running_instance()?;
        let context = self.context()?;
        crate::readiness::verify_auth(&context.user)?;
        let namespace = context.namespace.as_deref().unwrap_or("default");
        let manager_workloads = Workloads::candidate(manager, namespace)?;
        let ingress_workloads = Workloads::candidate(ingress, namespace)?;
        self.check_offline_admission(&context)?;
        let mut images = self.effective_offline_images(&context, manager, &manager_workloads)?;
        images.extend(self.effective_offline_images(&context, ingress, &ingress_workloads)?);
        self.verify_cached_images(&instance, &images)?;
        Ok(OfflineEvidence { instance, context })
    }

    /// Require every image in the runtime cache of every running node.
    ///
    /// # Errors
    /// Refuses an absent or stopped cluster, an image that a node does not hold and a name that
    /// is no image reference.
    #[implements("FR-066-AC-8")]
    pub fn require_cached_images(&self, images: &BTreeSet<String>) -> Result<(), Error> {
        self.verify_cached_images(&self.running_instance()?, images)
    }

    fn running_instance(&self) -> Result<Instance, Error> {
        self.observe()?
            .filter(|instance| instance.members().all(|node| node.running))
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Unavailable,
                    "Offline init needs running kind nodes to verify their image caches.",
                )
            })
    }

    fn verify_cached_images(
        &self,
        instance: &Instance,
        images: &BTreeSet<String>,
    ) -> Result<(), Error> {
        for member in instance.members() {
            for image in images {
                let result = self.provider(
                    Program::Docker,
                    &argv([
                        "exec",
                        "--",
                        member.id.as_str(),
                        "crictl",
                        "inspecti",
                        "--",
                        image,
                    ]),
                    &[],
                    PROVIDER_LIMIT,
                );
                match result {
                    Ok(output)
                        if serde_json::from_slice::<CachedImage>(&output.stdout)
                            .is_ok_and(|result| !result.status.id.is_empty()) => {}
                    Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
                    _ => {
                        return Err(Error::new(
                            ErrorCode::Unavailable,
                            format!("Could not verify cached image {image} on every kind node."),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn init_kind(
        &self,
        config: &BootstrapConfig,
        offline: Option<OfflineEvidence>,
    ) -> Result<(Context, bool), Error> {
        let mounts = &config.mounts;
        let observed = self.observe()?;
        let created = observed.is_none();
        if offline.as_ref().is_some_and(|before| {
            observed.as_ref().is_none_or(|current| {
                !before.instance.same_members(current)
                    || current.members().any(|node| !node.running)
            })
        }) {
            return Err(Error::new(
                ErrorCode::Target,
                "The kind nodes changed after offline image verification.",
            ));
        }
        if let Some(instance) = observed {
            for mount in mounts {
                let path = mount.path.to_str().ok_or_else(malformed)?;
                if instance
                    .members()
                    .any(|node| node.mounts.get(path).is_none_or(|source| source != path))
                {
                    return Err(Error::new(
                        ErrorCode::Target,
                        format!(
                            "Existing cluster does not provide required bind path {}.",
                            mount.path.display()
                        ),
                    ));
                }
            }
            let mut nodes = Vec::new();
            self.set_power(&instance, Power::Start, &mut nodes)?;
            if nodes
                .iter()
                .any(|node| node.outcome != MemberOutcome::Running)
            {
                return Err(Error::new(
                    ErrorCode::Failed,
                    "Could not resume all existing kind nodes.",
                ));
            }
        } else {
            let created = mounts.iter().filter(|mount| mount.create);
            for path in config
                .data_root
                .iter()
                .chain(created.map(|mount| &mount.path))
            {
                self.executor.check_cancelled()?;
                fs::create_dir_all(path).map_err(|_| {
                    Error::new(
                        ErrorCode::Failed,
                        "Could not prepare a configured host bind directory.",
                    )
                })?;
            }
            let config = kind_config(self.target.name(), config.ports, mounts)?;
            self.create_kind(&config)?;
        }
        self.provider(
            Program::Kind,
            &argv(["export", "kubeconfig", "--name", self.target.name()]),
            &[],
            PROVIDER_LIMIT,
        )?;
        let context = match offline {
            Some(evidence) => evidence.context,
            None => self.context()?,
        };
        if self.wait_api(&context)? {
            Ok((context, created))
        } else {
            Err(Error::new(
                ErrorCode::Timeout,
                "The selected Kubernetes API did not become ready.",
            ))
        }
    }

    fn install_manager(
        &self,
        context: &Context,
        manifest: ManifestInput,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.apply_source(context, manifest)?;
        for deployment in [
            "cert-manager",
            "cert-manager-cainjector",
            "cert-manager-webhook",
        ] {
            self.rollout(context, deployment, "cert-manager", timeout)?;
        }
        // A ready pod can still be unreachable through its Service.
        self.wait_webhook(
            context,
            CA,
            timeout,
            "The cert-manager webhook did not become ready.",
        )
    }

    fn install_issuers(&self, context: &Context) -> Result<(), Error> {
        for (kind, name, namespace, path, expected) in [
            (
                "clusterissuer",
                "ix-ca-issuer",
                "cert-manager",
                "/spec/selfSigned",
                serde_json::json!({}),
            ),
            (
                "certificate",
                "ix-ca",
                "cert-manager",
                "/spec/secretName",
                serde_json::json!("ix-ca-secret"),
            ),
            (
                "clusterissuer",
                "ix-local-issuer",
                "cert-manager",
                "/spec/ca/secretName",
                serde_json::json!("ix-ca-secret"),
            ),
        ] {
            if let Some(existing) = self.resource(context, kind, name, namespace)?
                && existing.pointer(path) != Some(&expected)
            {
                return Err(Error::new(
                    ErrorCode::Target,
                    format!("Existing {kind} {name} conflicts with local cluster bootstrap."),
                ));
            }
        }
        self.apply(context, CA)
    }

    fn install_ingress(
        &self,
        context: &Context,
        manifest: ManifestInput,
        timeout: Duration,
    ) -> Result<(), Error> {
        for job in [
            "ingress-nginx-admission-create",
            "ingress-nginx-admission-patch",
        ] {
            if let Some(existing) = self.resource(context, "job", job, "ingress-nginx")? {
                if existing
                    .pointer("/metadata/labels/app.kubernetes.io~1name")
                    .and_then(Value::as_str)
                    != Some("ingress-nginx")
                {
                    return Err(Error::new(
                        ErrorCode::Target,
                        "An existing admission job is outside the managed ingress setup.",
                    ));
                }
                if existing
                    .pointer("/status/conditions")
                    .and_then(Value::as_array)
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition.get("type").and_then(Value::as_str) == Some("Failed")
                                && condition.get("status").and_then(Value::as_str) == Some("True")
                        })
                    })
                {
                    self.kube(
                        context,
                        &argv([
                            "delete",
                            "job",
                            job,
                            "-n",
                            "ingress-nginx",
                            "--ignore-not-found",
                        ]),
                        &[],
                        PROVIDER_LIMIT,
                    )?;
                }
            }
        }
        self.apply_source(context, manifest)?;
        self.rollout(
            context,
            "ingress-nginx-controller",
            "ingress-nginx",
            timeout,
        )
    }

    fn configure_ingress(&self, context: &Context, timeout: Duration) -> Result<(), Error> {
        let missing = || {
            Error::new(
                ErrorCode::Provider,
                "The managed ingress-nginx controller was not observed.",
            )
        };
        let deployment = self
            .resource(
                context,
                "deployment",
                "ingress-nginx-controller",
                "ingress-nginx",
            )?
            .ok_or_else(missing)?;
        let config_map = self
            .resource(
                context,
                "configmap",
                "ingress-nginx-controller",
                "ingress-nginx",
            )?
            .ok_or_else(missing)?;
        for resource in [&deployment, &config_map] {
            if resource
                .pointer("/metadata/labels/app.kubernetes.io~1name")
                .and_then(Value::as_str)
                != Some("ingress-nginx")
            {
                return Err(Error::new(
                    ErrorCode::Target,
                    "The ingress controller resource is outside the managed ingress setup.",
                ));
            }
        }
        let args = deployment
            .pointer("/spec/template/spec/containers/0/args")
            .and_then(Value::as_array)
            .ok_or_else(malformed)?;
        let default = "--default-ssl-certificate=ingress-nginx/ix-tls";
        if !args.iter().any(|arg| arg.as_str() == Some(default)) {
            if args
                .iter()
                .filter_map(Value::as_str)
                .any(|arg| arg.starts_with("--default-ssl-certificate"))
            {
                return Err(Error::new(
                    ErrorCode::Target,
                    "Ingress controller already selects a different default cert.",
                ));
            }
            self.kube(context, &argv(["patch", "deployment", "ingress-nginx-controller", "-n", "ingress-nginx", "--type=json", "-p",
                r#"[{"op":"add","path":"/spec/template/spec/containers/0/args/-","value":"--default-ssl-certificate=ingress-nginx/ix-tls"}]"#]), &[], PROVIDER_LIMIT)?;
        }
        if ["/data/ssl-redirect", "/data/hsts"]
            .iter()
            .any(|key| config_map.pointer(key).and_then(Value::as_str) != Some("false"))
        {
            self.kube(
                context,
                &argv([
                    "patch",
                    "configmap",
                    "ingress-nginx-controller",
                    "-n",
                    "ingress-nginx",
                    "--type=merge",
                    "-p",
                    r#"{"data":{"ssl-redirect":"false","hsts":"false"}}"#,
                ]),
                &[],
                PROVIDER_LIMIT,
            )?;
        }
        self.rollout(
            context,
            "ingress-nginx-controller",
            "ingress-nginx",
            timeout,
        )?;
        self.wait_webhook(
            context,
            WEBHOOK_PROBE,
            timeout,
            "The ingress admission webhook did not become ready.",
        )
    }

    /// Wait until the API server can admit `probe` through the webhooks that receive it.
    #[implements("FR-066-AC-4")]
    fn wait_webhook(
        &self,
        context: &Context,
        probe: &[u8],
        timeout: Duration,
        unready: &'static str,
    ) -> Result<(), Error> {
        let deadline = self.executor.now() + timeout;
        while let Some(remaining) = time_left(self.executor, deadline) {
            match self.kube(
                context,
                &argv(["apply", "--dry-run=server", "-f", "-"]),
                probe,
                remaining.min(PROVIDER_LIMIT),
            ) {
                Ok(_) => return Ok(()),
                Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
                _ => nap(
                    self.executor,
                    deadline.min(self.executor.now() + Duration::from_secs(2)),
                )?,
            }
        }
        Err(Error::new(ErrorCode::Timeout, unready))
    }

    fn resource(
        &self,
        context: &Context,
        kind: &str,
        name: &str,
        namespace: &str,
    ) -> Result<Option<Value>, Error> {
        let response = self.kube(
            context,
            &argv([
                "get",
                kind,
                name,
                "-n",
                namespace,
                "--ignore-not-found",
                "-o",
                "json",
            ]),
            &[],
            PROVIDER_LIMIT,
        )?;
        if response.iter().all(u8::is_ascii_whitespace) {
            Ok(None)
        } else {
            serde_json::from_slice(&response)
                .map(Some)
                .map_err(|_| malformed())
        }
    }

    fn rollout(
        &self,
        context: &Context,
        name: &str,
        namespace: &str,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.kube(
            context,
            &argv([
                "rollout",
                "status",
                &format!("deployment/{name}"),
                "-n",
                namespace,
                &format!("--timeout={}s", timeout.as_secs()),
            ]),
            &[],
            timeout,
        )?;
        Ok(())
    }

    fn apply_source(&self, context: &Context, source: ManifestInput) -> Result<(), Error> {
        match source {
            ManifestInput::Local(bytes) => self.apply(context, &bytes),
            ManifestInput::Remote(url) => {
                let mut args = argv(["apply", "-f"]);
                args.push(url);
                self.kube(context, &args, &[], PROVIDER_LIMIT)?;
                Ok(())
            }
        }
    }

    fn apply(&self, context: &Context, document: &[u8]) -> Result<(), Error> {
        self.kube(
            context,
            &argv(["apply", "-f", "-"]),
            document,
            PROVIDER_LIMIT,
        )?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct CachedImage {
    status: CachedImageStatus,
}

#[derive(Deserialize)]
struct CachedImageStatus {
    id: String,
}

struct Progress<'a, F>(&'a mut F);

impl<F: FnMut(InitProgress)> Progress<'_, F> {
    fn emit(&mut self, phase: Phase, result: PhaseResult) {
        (self.0)(InitProgress { phase, result });
    }

    fn run<T>(
        &mut self,
        phase: Phase,
        execute: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.emit(phase, PhaseResult::Running);
        match execute() {
            Ok(value) => {
                self.emit(phase, PhaseResult::Completed);
                Ok(value)
            }
            Err(error) => {
                let status = if error.code() == ErrorCode::Interrupted {
                    PhaseResult::Interrupted
                } else {
                    PhaseResult::Failed
                };
                self.emit(phase, status);
                for skipped in PHASES.into_iter().skip_while(|item| *item != phase).skip(1) {
                    self.emit(skipped, PhaseResult::Skipped);
                }
                Err(error)
            }
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KindConfig<'a> {
    kind: &'static str,
    api_version: &'static str,
    name: &'a str,
    networking: Networking,
    nodes: [KindNode<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Networking {
    api_server_address: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KindNode<'a> {
    role: &'static str,
    extra_port_mappings: [PortMapping; 2],
    kubeadm_config_patches: [&'static str; 1],
    extra_mounts: Vec<MountBinding<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PortMapping {
    container_port: u16,
    host_port: u16,
    protocol: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MountBinding<'a> {
    host_path: &'a Path,
    container_path: &'a Path,
}

#[implements("FR-184-AC-3")]
fn kind_config(name: &str, ports: HostPorts, mounts: &[Mount]) -> Result<Vec<u8>, Error> {
    let mapping = |container_port, host_port| PortMapping {
        container_port,
        host_port,
        protocol: "TCP",
    };
    serde_json::to_vec(&KindConfig {
        kind: "Cluster",
        api_version: "kind.x-k8s.io/v1alpha4",
        name,
        networking: Networking { api_server_address: "127.0.0.1" },
        nodes: [KindNode {
            role: "control-plane",
            extra_port_mappings: [mapping(80, ports.http()), mapping(443, ports.https())],
            kubeadm_config_patches: ["kind: InitConfiguration\nnodeRegistration:\n  kubeletExtraArgs:\n    node-labels: ingress-ready=true\n"],
            extra_mounts: mounts.iter().map(|mount| MountBinding { host_path: &mount.path, container_path: &mount.path }).collect(),
        }],
    }).map_err(|_| malformed())
}

#[cfg(test)]
mod port_tests {
    use ix_trace_rs::trace;

    use super::{HostPorts, kind_config};

    #[trace("FR-184-AC-3")]
    #[test]
    fn node_ports_map_to_the_selected_host_ports() -> Result<(), Box<dyn std::error::Error>> {
        let ports = HostPorts::resolve(Some("8080"), Some("8443"))?;
        let config: serde_json::Value = serde_json::from_slice(&kind_config("a", ports, &[])?)?;
        for (index, container, host) in [(0, 80, 8080), (1, 443, 8443)] {
            let port = |member: &str| {
                config
                    .pointer(&format!("/nodes/0/extraPortMappings/{index}/{member}"))
                    .and_then(serde_json::Value::as_u64)
            };
            assert_eq!(port("containerPort"), Some(container));
            assert_eq!(port("hostPort"), Some(host));
        }
        Ok(())
    }
}
