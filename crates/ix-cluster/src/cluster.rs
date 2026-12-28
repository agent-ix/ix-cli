// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! kind/Docker authority, context verification, power, and teardown (FR-065, FR-068, FR-069).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ix_lifecycle::{EventSink, Transition};
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{
    ApiConnection, ApiReadiness, ClusterCompletion, ClusterEvent, ClusterState, CommandRequest,
    CommandResult, Error, ErrorCode, Executor, Holder, HostPorts, PowerCompletion, PowerState,
    Program, Redactor,
};

mod k3d;

pub(crate) const PROVIDER_LIMIT: Duration = Duration::from_secs(30);
const API_LIMIT: Duration = Duration::from_secs(60);
const API_INTERVAL: Duration = Duration::from_secs(2);
/// Time in which a mutation retries a refused lease, so that a status check cannot fail it.
const LEASE_LIMIT: Duration = Duration::from_secs(1);
const LEASE_INTERVAL: Duration = Duration::from_millis(50);
const CLUSTER_LABEL: &str = "io.x-k8s.kind.cluster";

/// Validated exact local cluster target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    name: String,
    k3d: bool,
}

impl Target {
    /// Resolve and validate the kind cluster name, with the shipped default.
    ///
    /// # Errors
    /// Returns invalid for an invalid or non-UTF-8 kind name.
    #[implements("FR-065-AC-1")]
    pub fn try_new(name: Option<&OsStr>) -> Result<Self, Error> {
        Self::named(name.unwrap_or_else(|| OsStr::new("platform")), false)
    }

    /// Select an already running k3d cluster for release operations.
    ///
    /// # Errors
    /// Refuses a missing, malformed or non-UTF-8 name.
    #[implements("FR-19490-AC-1", "FR-19490-AC-2")]
    pub fn existing_k3d(name: &OsStr) -> Result<Self, Error> {
        Self::named(name, true)
    }

    fn named(name: &OsStr, k3d: bool) -> Result<Self, Error> {
        let name = name
            .to_str()
            .filter(|name| dns_label(name) && name.len() <= 63)
            .ok_or_else(|| {
                let provider = if k3d { "k3d" } else { "kind" };
                Error::new(
                    ErrorCode::Invalid,
                    format!("Invalid {provider} cluster name."),
                )
            })?;
        Ok(Self {
            name: name.to_owned(),
            k3d,
        })
    }

    /// Exact provider cluster name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the target is an existing k3d cluster.
    #[must_use]
    pub const fn is_k3d(&self) -> bool {
        self.k3d
    }

    fn canonical_context(&self) -> String {
        let provider = if self.k3d { "k3d" } else { "kind" };
        format!("{provider}-{}", self.name())
    }
}

pub(crate) fn dns_label(text: &str) -> bool {
    let alphanumeric = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let bytes = text.as_bytes();
    bytes.first().is_some_and(alphanumeric)
        && bytes.last().is_some_and(alphanumeric)
        && bytes.iter().all(|byte| alphanumeric(byte) || *byte == b'-')
}

/// Input captured by the host before binding a cluster invocation.
#[derive(Clone, Copy)]
pub struct Environment<'a> {
    /// Explicit Docker context, when selected.
    pub docker_context: Option<&'a OsStr>,
    /// An explicit Docker endpoint, when selected without a context.
    pub docker_host: Option<&'a OsStr>,
    /// Effective kubeconfig path list, if supplied.
    pub kubeconfig: Option<&'a OsStr>,
    /// Common per-user lock directory, independent of the IX config root.
    pub lock_root: &'a Path,
}

/// Verified, immutable client configuration for nested providers.
pub struct Context {
    file: NamedTempFile,
    name: String,
    cluster_name: String,
    server: String,
    pub(crate) endpoint: SocketAddr,
    pub(crate) ca_data: String,
    pub(crate) user: serde_json::Value,
    pub(crate) namespace: Option<String>,
}

impl Context {
    /// Whether both contexts reach one API with the same trust and principal.
    pub(crate) fn same_authority(&self, other: &Self) -> bool {
        self.endpoint == other.endpoint && self.ca_data == other.ca_data && self.user == other.user
    }

    /// Path of the owner-only client configuration.
    #[must_use]
    pub fn kubeconfig(&self) -> &Path {
        self.file.path()
    }

    /// Name of the verified context in the supplied client configuration.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Verified local Kubernetes API URL.
    #[must_use]
    pub fn server(&self) -> &str {
        &self.server
    }

    /// Name of the selected cluster in the verified kubeconfig.
    #[must_use]
    pub fn cluster_name(&self) -> &str {
        &self.cluster_name
    }

    /// Encoded certificate authority of the verified Kubernetes API.
    #[must_use]
    pub fn ca_data(&self) -> &str {
        &self.ca_data
    }

    /// Require the selected principal to be an inline token or client certificate.
    ///
    /// # Errors
    /// Refuses contexts that depend on a credential subprocess.
    pub fn require_inline_auth(&self) -> Result<(), Error> {
        crate::readiness::verify_auth(&self.user)
    }
}

/// Identity of one kind instance.
///
/// Stopping and starting the nodes keeps it. Recreating the cluster changes it, even under the
/// same name. No kubeconfig context name takes part in it.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterIdentity {
    daemon: String,
    name: String,
    nodes: BTreeSet<String>,
}

impl ClusterIdentity {
    /// Exact kind name of the instance.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this instance took the place of `earlier` on the same daemon under the same name.
    #[must_use]
    pub fn replaces(&self, earlier: &Self) -> bool {
        self.daemon == earlier.daemon && self.name == earlier.name && self.nodes != earlier.nodes
    }
}

impl std::fmt::Display for ClusterIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}\n{}", self.daemon, self.name)?;
        self.nodes
            .iter()
            .try_for_each(|node| write!(formatter, "\n{node}"))
    }
}

/// An invocation-owned view of one verified local instance for another controller.
pub struct DeploymentContext {
    instance: Instance,
    identity: ClusterIdentity,
    target: Target,
    context: Context,
}

impl DeploymentContext {
    /// Immutable kubeconfig and selected context used for scoped observations.
    #[must_use]
    pub const fn context(&self) -> &Context {
        &self.context
    }

    /// Canonical cluster name for operator output.
    #[must_use]
    pub const fn target(&self) -> &Target {
        &self.target
    }

    /// Identity of the exact instance.
    #[must_use]
    pub const fn identity(&self) -> &ClusterIdentity {
        &self.identity
    }

    /// Host ports on which the instance publishes HTTP and HTTPS.
    #[must_use]
    #[implements("FR-162-AC-9")]
    pub fn published_ports(&self) -> HostPorts {
        let published = |port| {
            self.instance
                .members()
                .find_map(|member| member.published.get(&port).copied())
        };
        HostPorts::published(published(80), published(443))
    }
}

/// Cluster exclusion that one deployment guard keeps.
enum Exclusion<'a> {
    Acquired {
        _lease: File,
    },
    /// Lent by an operation that holds the exclusion for longer than the guard.
    Lent {
        _lease: &'a File,
    },
}

/// Exclusive native mutation scope for a verified deployment instance.
pub struct DeploymentGuard<'a> {
    _exclusion: Exclusion<'a>,
    context: &'a DeploymentContext,
}

impl DeploymentGuard<'_> {
    /// Verified deployment instance of this scope.
    #[must_use]
    pub const fn deployment(&self) -> &DeploymentContext {
        self.context
    }

    /// Original immutable invocation context while mutation exclusion is held.
    #[must_use]
    pub const fn context(&self) -> &Context {
        self.context.context()
    }
}

/// Optional start hook, composed by the deployment and tunnel providers.
pub trait TunnelHook {
    /// Reconcile bound intent without prompting for credentials.
    ///
    /// # Errors
    /// Returns a safe warning diagnostic on reconciliation failure.
    fn reconcile(&mut self, identity: &ClusterIdentity, context: &Context) -> Result<(), Error>;
}

/// Bound authority for one local cluster invocation.
pub struct Cluster<'a, E: Executor> {
    pub(crate) executor: &'a E,
    pub(crate) target: Target,
    endpoint: String,
    daemon_id: String,
    kubeconfig: Option<&'a OsStr>,
    lock_root: &'a Path,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Member {
    pub(crate) id: String,
    pub(crate) running: bool,
    pub(crate) mounts: BTreeMap<String, String>,
    /// Host port of each published container port.
    pub(crate) published: BTreeMap<u16, u16>,
}

#[derive(Debug)]
pub(crate) struct Instance {
    members: BTreeMap<String, Member>,
    k3d_api: Option<k3d::PublishedApi>,
}

impl Instance {
    fn ids(&self) -> BTreeSet<&str> {
        self.members
            .values()
            .map(|member| member.id.as_str())
            .collect()
    }

    pub(crate) fn members(&self) -> impl Iterator<Item = &Member> {
        self.members.values()
    }

    /// Every member name with whether its container runs.
    pub(crate) fn powers(&self) -> impl Iterator<Item = (&str, bool)> {
        self.members
            .iter()
            .map(|(name, member)| (name.as_str(), member.running))
    }

    pub(crate) fn same_members(&self, other: &Self) -> bool {
        self.k3d_api == other.k3d_api
            && self
                .members
                .iter()
                .map(|(name, member)| (name, &member.id))
                .eq(other
                    .members
                    .iter()
                    .map(|(name, member)| (name, &member.id)))
    }
}

/// Desired container power state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Power {
    /// Make nodes run.
    Start,
    /// Stop nodes while preserving storage.
    Stop,
}

/// Result for one member node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemberReport {
    /// Verified container name for operator display.
    pub node: String,
    /// Actual provider outcome for the requested transition.
    pub outcome: MemberOutcome,
}

/// Observed outcome of a requested member power transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberOutcome {
    /// Verified in the running state.
    Running,
    /// Verified in the stopped state.
    Stopped,
    /// Docker reported failure or the requested state was not reached.
    Failed,
    /// No transition was dispatched and there is no verified resulting state.
    Skipped,
    /// A transition was dispatched but its result could not be verified.
    Unknown,
}

impl MemberOutcome {
    /// Stable display value for the requested power transition.
    #[must_use]
    pub const fn state(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Failed => "transition failed",
            Self::Skipped => "skipped",
            Self::Unknown => "transition outcome unknown",
        }
    }

    /// Whether the requested state was verified.
    #[must_use]
    pub const fn verified(self) -> bool {
        matches!(self, Self::Running | Self::Stopped)
    }
}

/// Outcome of an existing cluster power operation.
#[derive(Debug, Default)]
pub struct PowerReport {
    /// Result for each observed member.
    pub nodes: Vec<MemberReport>,
    /// Reachability result for a start, absent for a stop.
    pub api_ready: Option<bool>,
    /// Optional tunnel outcome. It cannot fail the start.
    pub tunnel_warning: Option<String>,
}

/// A terminal power operation error with the member results known at that point.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct PowerFailure {
    #[source]
    error: Error,
    report: PowerReport,
}

impl PowerFailure {
    /// Stable error classification.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        self.error.code()
    }

    /// Separate the retained report and the diagnostic for rendering.
    #[must_use]
    pub fn into_parts(self) -> (PowerReport, Error) {
        (self.report, self.error)
    }
}

/// Interactive teardown question.
#[derive(Clone, Copy)]
pub enum Question<'a> {
    /// Confirm intent to delete the named cluster.
    Delete(&'a str),
    /// Ask for the verbatim name of the selected cluster.
    Name(&'a str),
}

/// Authorization reply with distinct input and cancellation outcomes.
pub enum PromptReply {
    /// Affirmative confirmation.
    Confirmed,
    /// Explicit decline, dismissal, or end of input.
    Cancelled,
    /// The exact text submitted at the name gate.
    Text(String),
}

/// Terminal disposition for the teardown path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownReport {
    /// Deletion and resulting absence were confirmed.
    Deleted,
    /// Successful discovery established absence.
    Absent,
    /// The operator refused or dismissed a confirmation.
    Cancelled,
}

/// Observed result of creating a kind cluster and checking its API.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CreateOutcome {
    /// The invocation created the selected cluster and verified its API.
    Created,
    /// The selected cluster was already present and its API is ready.
    AlreadyExists,
    /// The selected cluster was verified present and API readiness could not be confirmed.
    PresentUnready,
}

impl<E: Executor> Cluster<'_, E> {
    /// Bind a logical cluster target to one local Docker daemon.
    ///
    /// # Errors
    /// Returns a typed diagnostic if the selected provider is unavailable or cannot be bound.
    pub fn connect<'a>(
        executor: &'a E,
        target: Target,
        env: Environment<'a>,
    ) -> Result<Cluster<'a, E>, Error> {
        let docker = |args: &[OsString]| {
            require(
                executor.execute(CommandRequest {
                    program: Program::Docker,
                    args,
                    input: &[],
                    docker_host: None,
                    kubeconfig: None,
                    timeout: PROVIDER_LIMIT,
                })?,
                "resolve Docker context",
                &[],
                &serde_json::Value::Null,
            )
        };
        let endpoint = if let Some(host) = env.docker_host.filter(|_| env.docker_context.is_none())
        {
            host.to_str()
                .map(str::to_owned)
                .ok_or_else(invalid_provider)?
        } else {
            let name = if let Some(context) = env.docker_context {
                context.to_os_string()
            } else {
                OsString::from(output_text(docker(&argv(["context", "show"]))?)?.trim())
            };
            let mut args = argv([
                "context",
                "inspect",
                "--format",
                "{{.Endpoints.docker.Host}}",
                "--",
            ]);
            args.push(name);
            output_text(docker(&args)?)?.trim().to_owned()
        };
        if !endpoint
            .strip_prefix("unix://")
            .is_some_and(|path| Path::new(path).is_absolute())
        {
            return Err(invalid_provider());
        }
        let mut cluster = Cluster {
            executor,
            target,
            endpoint,
            daemon_id: String::new(),
            kubeconfig: env.kubeconfig,
            lock_root: env.lock_root,
        };
        cluster.daemon_id = cluster.daemon()?;
        Ok(cluster)
    }

    /// Return the exact selected cluster name.
    #[must_use]
    pub const fn target(&self) -> &Target {
        &self.target
    }

    /// Return the resolved address of the bound Docker daemon.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Return the identity that the bound Docker daemon reported.
    #[must_use]
    pub fn daemon_id(&self) -> &str {
        &self.daemon_id
    }

    /// Whether the bound daemon has this cluster.
    ///
    /// # Errors
    /// Refuses a changed daemon and an unobservable membership.
    #[implements("FR-184-AC-4")]
    pub fn exists(&self) -> Result<bool, Error> {
        Ok(self.observe()?.is_some())
    }

    /// Capture the exact instance and its verified client context without taking a write lease.
    ///
    /// # Errors
    /// Fails if the current instance or local API authority cannot be verified.
    #[implements("FR-109-AC-2", "FR-126-AC-1", "FR-19490-AC-1", "FR-19490-AC-2")]
    pub fn deployment_context(&self) -> Result<DeploymentContext, Error> {
        let instance = self.deployment_instance()?;
        let context = match &instance.k3d_api {
            Some(api) => self.k3d_context(api)?,
            None => self.context()?,
        };
        context.require_inline_auth()?;
        if !self.deployment_instance()?.same_members(&instance) {
            return Err(changed());
        }
        Ok(DeploymentContext {
            identity: self.identity(&instance),
            instance,
            target: self.target.clone(),
            context,
        })
    }

    fn deployment_instance(&self) -> Result<Instance, Error> {
        if self.target.is_k3d() {
            self.k3d_instance()
        } else {
            self.existing()
        }
    }

    /// Acquire the lifecycle write lease and reverify the deployment instance.
    ///
    /// # Errors
    /// Fails on contention, replacement or an unverifiable API binding.
    #[implements("FR-109-AC-1", "FR-109-AC-2", "FR-19490-AC-2")]
    pub fn guard_deployment<'a>(
        &self,
        bound: &'a DeploymentContext,
    ) -> Result<DeploymentGuard<'a>, Error> {
        let lease = self.lease()?;
        self.reverify(bound)?;
        Ok(DeploymentGuard {
            _exclusion: Exclusion::Acquired { _lease: lease },
            context: bound,
        })
    }

    /// Reverify the deployment instance under a lease that this cluster operation holds.
    #[implements("FR-109-AC-1", "FR-109-AC-2")]
    pub(crate) fn lend_guard<'a>(
        &self,
        lease: &'a File,
        bound: &'a DeploymentContext,
    ) -> Result<DeploymentGuard<'a>, Error> {
        self.reverify(bound)?;
        Ok(DeploymentGuard {
            _exclusion: Exclusion::Lent { _lease: lease },
            context: bound,
        })
    }

    pub(crate) fn reverify(&self, bound: &DeploymentContext) -> Result<(), Error> {
        let current = self.deployment_context()?;
        if current.identity != bound.identity
            || !current.instance.same_members(&bound.instance)
            || !current.context.same_authority(&bound.context)
        {
            return Err(changed());
        }
        Ok(())
    }

    fn daemon(&self) -> Result<String, Error> {
        let result = self.provider(
            Program::Docker,
            &argv(["info", "--format", "{{.ID}}"]),
            &[],
            PROVIDER_LIMIT,
        )?;
        let id = output_text(result)?.trim().to_owned();
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b':' | b'_'))
        {
            return Err(invalid_provider());
        }
        Ok(id)
    }

    /// Run one Docker, kind or Make command against the bound Docker endpoint.
    ///
    /// # Errors
    /// Returns a typed transport, timeout or interruption failure. A nonzero exit is a result.
    #[implements("FR-109-AC-2")]
    pub fn command(
        &self,
        program: Program,
        args: &[OsString],
        timeout: Duration,
    ) -> Result<CommandResult, Error> {
        self.execute_provider(program, args, &[], timeout)
    }

    /// Observe the node names again and confirm that no node was replaced.
    ///
    /// # Errors
    /// Refuses a changed or unobservable membership.
    #[implements("FR-110-AC-4")]
    pub fn deployment_nodes(&self, bound: &DeploymentContext) -> Result<BTreeSet<String>, Error> {
        let current = self.existing()?;
        if !current.same_members(&bound.instance) {
            return Err(changed());
        }
        Ok(current.members.into_keys().collect())
    }

    /// Hold the selected cluster's mutation lock for the lifetime of the file.
    ///
    /// A refused lock is retried for one second, because a status check can hold it briefly.
    ///
    /// # Errors
    /// Refuses a conflicting operation or an unusable lock directory.
    #[implements("FR-065-AC-4", "FR-103-AC-4", "FR-209-AC-4")]
    pub fn lease(&self) -> Result<File, Error> {
        self.executor.check_cancelled()?;
        fs::create_dir_all(self.lock_root).map_err(|_| lock_error())?;
        let file = lock_options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lock_path())
            .map_err(|_| lock_error())?;
        let deadline = self.executor.now() + LEASE_LIMIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(_)) => return Err(lock_error()),
            }
            if time_left(self.executor, deadline).is_none() {
                return Err(Error::new(
                    ErrorCode::Busy,
                    "A lifecycle mutation for the selected cluster is already running.",
                ));
            }
            nap(
                self.executor,
                deadline.min(self.executor.now() + LEASE_INTERVAL),
            )?;
        }
    }

    /// Whether another process holds the mutation lock now.
    ///
    /// The check takes a shared lock, so two checks do not report each other.
    #[implements("FR-209-AC-4")]
    pub(crate) fn holder(&self) -> Holder {
        let file = match lock_options().open(self.lock_path()) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Holder::Idle,
            Err(_) => return Holder::Unknown,
        };
        match file.try_lock_shared() {
            Ok(()) => Holder::Idle,
            Err(TryLockError::WouldBlock) => Holder::Held,
            Err(TryLockError::Error(_)) => Holder::Unknown,
        }
    }

    fn lock_path(&self) -> PathBuf {
        let id = self.daemon_id.replace(':', ".");
        if self.target.is_k3d() {
            return self
                .lock_root
                .join(format!("{id}.k3d.{}.lock", self.target.name()));
        }
        self.lock_root
            .join(format!("{id}.{}.lock", self.target.name()))
    }

    pub(crate) fn provider(
        &self,
        program: Program,
        args: &[OsString],
        input: &[u8],
        timeout: Duration,
    ) -> Result<CommandResult, Error> {
        let result = self.execute_provider(program, args, input, timeout)?;
        require(
            result,
            match program {
                Program::Docker => "Docker request",
                Program::Kind => "kind request",
                Program::Kubectl => "Kubernetes request",
                Program::Helm => "Helm request",
                Program::Make => "source build",
                Program::Browser => "browser vault",
            },
            input,
            &serde_json::Value::Null,
        )
    }

    fn execute_provider(
        &self,
        program: Program,
        args: &[OsString],
        input: &[u8],
        timeout: Duration,
    ) -> Result<CommandResult, Error> {
        self.executor.execute(CommandRequest {
            program,
            args,
            input,
            docker_host: Some(&self.endpoint),
            kubeconfig: self.kubeconfig,
            timeout,
        })
    }

    #[implements("FR-065-AC-3")]
    pub(crate) fn observe(&self) -> Result<Option<Instance>, Error> {
        if self.target.is_k3d() {
            return Err(k3d::release_only());
        }
        if self.daemon()? != self.daemon_id {
            return Err(changed());
        }
        let clusters = self.provider(
            Program::Kind,
            &argv(["get", "clusters"]),
            &[],
            PROVIDER_LIMIT,
        )?;
        let clusters = output_text(clusters).map_err(|_| invalid_membership())?;
        if !inventory(&clusters)?.contains(self.target.name()) {
            return Ok(None);
        }
        let nodes = self.provider(
            Program::Kind,
            &argv(["get", "nodes", "--name", self.target.name()]),
            &[],
            PROVIDER_LIMIT,
        )?;
        let nodes = output_text(nodes).map_err(|_| invalid_membership())?;
        let names = inventory(&nodes)?;
        if names.is_empty() {
            return Err(changed());
        }
        let mut args = argv(["inspect", "--type=container", "--"]);
        args.extend(names.iter().map(OsString::from));
        let inspected = self.provider(Program::Docker, &args, &[], PROVIDER_LIMIT)?;
        let containers: Vec<Container> =
            serde_json::from_slice(&inspected.stdout).map_err(|_| invalid_membership())?;
        let mut members = BTreeMap::new();
        for container in containers {
            let Some(name) = container.name.strip_prefix('/') else {
                return Err(changed());
            };
            if !names.contains(name)
                || container
                    .config
                    .labels
                    .get(CLUSTER_LABEL)
                    .map(String::as_str)
                    != Some(self.target.name())
                || container.id.len() != 64
                || !container.id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(changed());
            }
            let name = name.to_owned();
            let member = Member::from(container);
            if members.insert(name, member).is_some() {
                return Err(changed());
            }
        }
        let instance = Instance {
            members,
            k3d_api: None,
        };
        if instance.members.len() != names.len() || instance.ids().len() != names.len() {
            return Err(changed());
        }
        Ok(Some(instance))
    }

    fn identity(&self, instance: &Instance) -> ClusterIdentity {
        ClusterIdentity {
            daemon: self.daemon_id.clone(),
            name: self.target.name().to_owned(),
            nodes: instance.ids().into_iter().map(str::to_owned).collect(),
        }
    }

    pub(crate) fn existing(&self) -> Result<Instance, Error> {
        self.observe()?.ok_or_else(|| {
            Error::new(
                ErrorCode::Absent,
                format!(
                    "No kind cluster '{}'. Run `ix local init` first.",
                    self.target.name()
                ),
            )
        })
    }

    #[implements("FR-065-AC-2", "FR-071-AC-3")]
    /// Bind an operation to the selected kind endpoint, trust and kubeconfig principal.
    ///
    /// # Errors
    /// Returns a redacted diagnostic if the authority cannot be verified.
    pub fn context(&self) -> Result<Context, Error> {
        self.select_context(false)
    }

    /// Bind the explicitly selected principal for standalone identity operations.
    ///
    /// # Errors
    /// Refuses a current context that cannot be verified for the selected target.
    #[implements("FR-095-AC-1")]
    pub fn identity_context(&self) -> Result<Context, Error> {
        self.select_context(true)
    }

    fn select_context(&self, require_current: bool) -> Result<Context, Error> {
        if self.target.is_k3d() {
            return Err(k3d::release_only());
        }
        let kind = self
            .provider(
                Program::Kind,
                &argv(["get", "kubeconfig", "--name", self.target.name()]),
                &[],
                PROVIDER_LIMIT,
            )
            .map_err(context_read_error)?;
        let kind: KubeConfig = yaml_serde::from_slice(&kind.stdout).map_err(|_| context_error())?;
        let canonical = self.target.canonical_context();
        let expected = kind.identity(&canonical).ok_or_else(context_error)?;
        let endpoint = expected.local_endpoint().ok_or_else(context_error)?;

        let config = self
            .provider(
                Program::Kubectl,
                &argv(["config", "view", "--flatten", "--raw", "-o", "json"]),
                &[],
                PROVIDER_LIMIT,
            )
            .map_err(context_read_error)?;
        let config: KubeConfig =
            serde_json::from_slice(&config.stdout).map_err(|_| context_error())?;
        if kind.api_version != "v1"
            || kind.kind != "Config"
            || config.api_version != "v1"
            || config.kind != "Config"
        {
            return Err(context_error());
        }
        if config.has_context(&canonical) && config.identity(&canonical) != Some(expected) {
            return Err(context_error());
        }
        if config.has_context(&config.current) && config.identity(&config.current).is_none() {
            return Err(context_error());
        }
        let name = if config.identity(&config.current) == Some(expected) {
            config.current.clone()
        } else if !require_current && config.identity(&canonical) == Some(expected) {
            canonical
        } else {
            return Err(context_error());
        };
        config.bind(name, endpoint, expected.server.clone())
    }

    pub(crate) fn kube(
        &self,
        context: &Context,
        args: &[OsString],
        input: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, Error> {
        let mut bound_args = vec![OsString::from("--context"), OsString::from(context.name())];
        bound_args.extend_from_slice(args);
        let response = self.executor.execute(CommandRequest {
            program: Program::Kubectl,
            args: &bound_args,
            input,
            docker_host: Some(&self.endpoint),
            kubeconfig: Some(context.kubeconfig().as_os_str()),
            timeout,
        })?;
        Ok(require(response, "Kubernetes request", input, &context.user)?.stdout)
    }

    /// Start or stop only the selected cluster's verified member containers.
    ///
    /// # Errors
    /// Returns unavailable authority, conflicting mutation or interruption along
    /// with the observed member results.
    #[implements(
        "FR-068-AC-1",
        "FR-068-AC-2",
        "FR-068-AC-3",
        "FR-068-AC-4",
        "FR-068-AC-5",
        "FR-068-AC-6"
    )]
    pub fn power(
        &self,
        desired: Power,
        optional_hook: Option<&mut dyn TunnelHook>,
    ) -> Result<PowerReport, PowerFailure> {
        self.power_observed(desired, optional_hook, false, &mut |_| {})
    }

    /// Start or stop the cluster and deliver typed evidence to the caller's sink.
    ///
    /// # Errors
    /// Returns the same error and partial report as [`Self::power`].
    pub fn power_with_events(
        &self,
        desired: Power,
        optional_hook: Option<&mut dyn TunnelHook>,
        events: &mut impl EventSink<ClusterEvent>,
    ) -> Result<PowerReport, PowerFailure> {
        self.power_observed(desired, optional_hook, true, events)
    }

    fn power_observed(
        &self,
        desired: Power,
        optional_hook: Option<&mut dyn TunnelHook>,
        observe_health: bool,
        events: &mut impl EventSink<ClusterEvent>,
    ) -> Result<PowerReport, PowerFailure> {
        let mut report = PowerReport::default();
        let mut active = None;
        let mut tunnel_warning_code = None;
        let mut start_state = None;
        let result = (|| {
            let _lease = self.lease()?;
            let instance = self.existing()?;
            self.executor.check_cancelled()?;
            let prior = if instance.powers().all(|(_, running)| !running) {
                Some(PowerState::Halted)
            } else if instance.powers().any(|(_, running)| !running) {
                Some(PowerState::Degraded)
            } else {
                None
            };
            let phase = match desired {
                Power::Start => PowerState::Starting,
                Power::Stop => PowerState::Halting,
            };
            let identity = self.identity(&instance);
            events.emit(ClusterEvent::State(Transition::new(
                identity.clone(),
                prior,
                Some(phase),
            )));
            active = Some((identity, phase));
            self.set_power(&instance, desired, &mut report.nodes)?;
            if desired == Power::Start {
                let api_ready = self.observe_start(
                    &instance,
                    &mut report,
                    optional_hook,
                    &mut tunnel_warning_code,
                )?;
                if api_ready && observe_health {
                    start_state = self.verified_start_state(&instance)?;
                }
            }
            self.executor.check_cancelled()
        })();
        for member in &report.nodes {
            events.emit(ClusterEvent::Member(member.clone()));
        }
        if let Some(code) = tunnel_warning_code {
            events.emit(ClusterEvent::Warning(code));
        }
        let code = if let Err(error) = &result {
            Some(error.code())
        } else if report.api_ready == Some(false) {
            Some(ErrorCode::Timeout)
        } else if report.nodes.iter().any(|member| !member.outcome.verified()) {
            Some(ErrorCode::Failed)
        } else {
            None
        };
        if let Some((identity, phase)) = active {
            let final_state = match (result.is_ok(), code, desired) {
                (true, None, Power::Stop) => Some(PowerState::Halted),
                (true, None, Power::Start) => start_state,
                (true, Some(ErrorCode::Timeout), _) => Some(PowerState::Degraded),
                _ => None,
            };
            events.emit(ClusterEvent::State(Transition::new(
                identity,
                Some(phase),
                final_state,
            )));
        }
        events.emit(ClusterEvent::Finished(ClusterCompletion::Power(
            PowerCompletion {
                nodes: report.nodes.clone(),
                api_ready: report.api_ready,
                code,
            },
        )));
        match result {
            Ok(()) => Ok(report),
            Err(error) => Err(PowerFailure { error, report }),
        }
    }

    fn verified_start_state(&self, initial: &Instance) -> Result<Option<PowerState>, Error> {
        let observed = self.probe()?.status.state;
        match self.existing() {
            Ok(current) if !current.same_members(initial) => return Err(changed()),
            Err(error) if observation_unavailable(&error) => return Ok(None),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        Ok(match observed {
            ClusterState::Ready => Some(PowerState::Ready),
            ClusterState::Degraded => Some(PowerState::Degraded),
            ClusterState::Absent | ClusterState::Halted | ClusterState::Unknown => None,
        })
    }

    fn observe_start(
        &self,
        initial: &Instance,
        report: &mut PowerReport,
        optional_hook: Option<&mut dyn TunnelHook>,
        warning: &mut Option<ErrorCode>,
    ) -> Result<bool, Error> {
        let context = self.context()?;
        let ready = self.wait_api(&context)?;
        report.api_ready = Some(ready);
        if ready {
            self.executor.check_cancelled()?;
            let identity = match self.existing() {
                Ok(current) if current.same_members(initial) => self.identity(&current),
                Ok(_) => return Err(changed()),
                Err(error) if optional_hook.is_some() && observation_unavailable(&error) => {
                    *warning = Some(error.code());
                    report.tunnel_warning = Some(error.to_string());
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };
            if let Some(hook) = optional_hook {
                match hook.reconcile(&identity, &context) {
                    Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
                    Err(error) => {
                        *warning = Some(error.code());
                        report.tunnel_warning = Some(error.to_string());
                    }
                    Ok(()) => {}
                }
            }
        }
        Ok(ready)
    }

    pub(crate) fn set_power(
        &self,
        initial: &Instance,
        desired: Power,
        reports: &mut Vec<MemberReport>,
    ) -> Result<(), Error> {
        let (verb, running, verified) = match desired {
            Power::Start => ("start", true, MemberOutcome::Running),
            Power::Stop => ("stop", false, MemberOutcome::Stopped),
        };
        *reports = initial
            .members
            .keys()
            .map(|name| MemberReport {
                node: name.clone(),
                outcome: MemberOutcome::Skipped,
            })
            .collect();
        for report in reports {
            self.executor.check_cancelled()?;
            let member = match self.observe_member(initial, &report.node) {
                Ok(member) => member,
                Err(error) if observation_unavailable(&error) => continue,
                Err(error) => return Err(error),
            };
            if member.running == running {
                report.outcome = verified;
                continue;
            }
            report.outcome = MemberOutcome::Unknown;
            match self.execute_provider(
                Program::Docker,
                &argv([verb, "--", member.id.as_str()]),
                &[],
                PROVIDER_LIMIT,
            ) {
                Ok(CommandResult { code: Some(0), .. }) => {}
                Ok(CommandResult { code: Some(_), .. }) => {
                    report.outcome = MemberOutcome::Failed;
                    continue;
                }
                Ok(CommandResult { code: None, .. }) => continue,
                Err(error) if observation_unavailable(&error) => continue,
                Err(error) => return Err(error),
            }
            match self.observe_member(initial, &report.node) {
                Ok(member) if member.running == running => report.outcome = verified,
                Ok(_) => report.outcome = MemberOutcome::Failed,
                Err(error) if observation_unavailable(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn observe_member(&self, initial: &Instance, name: &str) -> Result<Member, Error> {
        let mut current = self.existing()?;
        if !current.same_members(initial) {
            return Err(changed());
        }
        current.members.remove(name).ok_or_else(changed)
    }

    #[implements("FR-068-AC-4")]
    pub(crate) fn wait_api(&self, context: &Context) -> Result<bool, Error> {
        crate::readiness::verify_auth(&context.user)?;
        let deadline = self.executor.now() + API_LIMIT;
        let mut forbidden = false;
        while let Some(remaining) = time_left(self.executor, deadline) {
            let tick = self.executor.now();
            if self
                .executor
                .connect_api(context.endpoint, remaining.min(API_INTERVAL))?
                == ApiConnection::Connected
            {
                let Some(remaining) = time_left(self.executor, deadline) else {
                    break;
                };
                let readiness = self
                    .executor
                    .api_readiness(context, remaining.min(API_INTERVAL))?;
                if readiness == ApiReadiness::Ready {
                    return Ok(true);
                }
                forbidden = readiness == ApiReadiness::Forbidden;
            }
            nap(self.executor, deadline.min(tick + API_INTERVAL))?;
        }
        if forbidden {
            return Err(crate::readiness::denied());
        }
        Ok(false)
    }

    /// Create the selected kind cluster and verify its API under the cluster lease.
    ///
    /// # Errors
    /// Refuses unverified authority and reports provider or readiness failure.
    #[implements("FR-162-AC-12")]
    pub fn create_ready(&self) -> Result<CreateOutcome, Error> {
        let _lease = self.lease()?;
        let (before, outcome) = if let Some(instance) = self.observe()? {
            (instance, CreateOutcome::AlreadyExists)
        } else {
            let config = br#"{"kind":"Cluster","apiVersion":"kind.x-k8s.io/v1alpha4","networking":{"apiServerAddress":"127.0.0.1"}}"#;
            let instance = self.create_kind(config)?;
            self.provider(
                Program::Kind,
                &argv(["export", "kubeconfig", "--name", self.target.name()]),
                &[],
                PROVIDER_LIMIT,
            )?;
            (instance, CreateOutcome::Created)
        };
        let context = self.context()?;
        let ready = match self.wait_api(&context) {
            Ok(ready) => ready,
            Err(error)
                if outcome == CreateOutcome::AlreadyExists
                    && matches!(
                        error.code(),
                        ErrorCode::Timeout
                            | ErrorCode::ApiDenied
                            | ErrorCode::ApiAuthUnsupported
                            | ErrorCode::Provider
                            | ErrorCode::Unavailable
                    ) =>
            {
                false
            }
            Err(error) => return Err(error),
        };
        if !self.existing()?.same_members(&before) {
            return Err(changed());
        }
        match (outcome, ready) {
            (_, true) => Ok(outcome),
            (CreateOutcome::AlreadyExists, false) => Ok(CreateOutcome::PresentUnready),
            _ => Err(Error::new(
                ErrorCode::Timeout,
                "The selected Kubernetes API did not become ready.",
            )),
        }
    }

    /// Create the selected target with the caller's admitted kind configuration.
    pub(crate) fn create_kind(&self, config: &[u8]) -> Result<Instance, Error> {
        self.provider(
            Program::Kind,
            &argv([
                "create",
                "cluster",
                "--config",
                "-",
                "--name",
                self.target.name(),
            ]),
            config,
            Duration::from_secs(300),
        )?;
        self.existing()
    }

    /// Tear down only the selected cluster after confirmation.
    ///
    /// # Errors
    /// Returns a failure when confirmation, authority or provider outcome cannot be verified.
    #[implements(
        "FR-069-AC-1",
        "FR-069-AC-2",
        "FR-069-AC-3",
        "FR-069-AC-4",
        "FR-069-AC-5"
    )]
    pub fn down(
        &self,
        yes: bool,
        mut prompt: impl FnMut(Question<'_>) -> Result<PromptReply, Error>,
    ) -> Result<DownReport, Error> {
        let displayed = if yes {
            None
        } else {
            let initial = match self.observe() {
                Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
                result => result,
            };
            self.executor.check_cancelled()?;
            let confirmation = prompt(Question::Delete(self.target.name()))?;
            self.executor.check_cancelled()?;
            if !matches!(confirmation, PromptReply::Confirmed) {
                return Ok(DownReport::Cancelled);
            }
            let name = prompt(Question::Name(self.target.name()))?;
            self.executor.check_cancelled()?;
            match name {
                PromptReply::Text(name) if name == self.target.name() => {}
                PromptReply::Text(_) => {
                    return Err(Error::new(
                        ErrorCode::Mismatch,
                        format!(
                            "Name did not match '{}'. Cluster was not deleted.",
                            self.target.name()
                        ),
                    ));
                }
                _ => return Ok(DownReport::Cancelled),
            }
            Some(initial?)
        };
        let _lease = self.lease()?;
        let Some(current) = self.observe()? else {
            return Ok(DownReport::Absent);
        };
        if displayed.as_ref().is_some_and(|before| {
            before
                .as_ref()
                .is_none_or(|before| !before.same_members(&current))
        }) {
            return Err(changed());
        }
        self.executor.check_cancelled()?;
        self.provider(
            Program::Kind,
            &argv(["delete", "cluster", "--name", self.target.name()]),
            &[],
            PROVIDER_LIMIT,
        )?;
        if self.observe()?.is_some() {
            return Err(Error::new(
                ErrorCode::Failed,
                "kind did not confirm cluster deletion.",
            ));
        }
        Ok(DownReport::Deleted)
    }
}

pub(crate) fn argv<const N: usize>(parts: [&str; N]) -> Vec<OsString> {
    parts.into_iter().map(OsString::from).collect()
}

/// Accept a successful result, or report the action, its status and the redacted error text.
///
/// `input` is the submitted manifest and `user` the selected principal. Both hold secrets that
/// the provider may repeat.
#[implements("FR-065-AC-6")]
fn require(
    result: CommandResult,
    action: &str,
    input: &[u8],
    user: &serde_json::Value,
) -> Result<CommandResult, Error> {
    if result.code == Some(0) {
        return Ok(result);
    }
    let status = result
        .code
        .map_or_else(|| "unknown".into(), |code| code.to_string());
    let failure = format!("{action} failed (status {status})");
    let text = if result.stderr.is_empty() {
        String::new()
    } else {
        Redactor::from_request(input, user)
            .map(|known| known.diagnostic(&String::from_utf8_lossy(&result.stderr)))
            .unwrap_or_default()
    };
    let message = if text.is_empty() {
        format!("{failure}.")
    } else {
        format!("{failure}: {text}")
    };
    Err(Error::new(ErrorCode::Provider, message))
}

fn output_text(result: CommandResult) -> Result<String, Error> {
    String::from_utf8(result.stdout).map_err(|_| malformed())
}

fn inventory(output: &str) -> Result<BTreeSet<&str>, Error> {
    if output.trim() == "No kind clusters found." {
        return Ok(BTreeSet::new());
    }
    let mut names = BTreeSet::new();
    for name in output
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if !dns_label(name) || !names.insert(name) {
            return Err(invalid_membership());
        }
    }
    Ok(names)
}

pub(crate) fn malformed() -> Error {
    Error::new(
        ErrorCode::Provider,
        "Provider returned invalid or ambiguous data.",
    )
}

fn invalid_membership() -> Error {
    Error::new(
        ErrorCode::Target,
        "The provider returned invalid cluster membership evidence.",
    )
}

fn observation_unavailable(error: &Error) -> bool {
    matches!(error.code(), ErrorCode::Provider | ErrorCode::Timeout)
}

pub(crate) fn changed() -> Error {
    Error::new(
        ErrorCode::Target,
        "Selected cluster membership or provider identity changed. Retry after checking the target.",
    )
}

fn context_error() -> Error {
    Error::new(
        ErrorCode::Target,
        "The selected kubeconfig does not verify against the named kind cluster.",
    )
}

fn context_read_error(error: Error) -> Error {
    if error.code() == ErrorCode::Interrupted {
        error
    } else {
        context_error()
    }
}

fn invalid_provider() -> Error {
    Error::new(
        ErrorCode::Target,
        "The selected Docker provider is not a verified local Unix socket.",
    )
}

/// Options that open the lock file for reading and never follow a link.
fn lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt as _;
        options
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits().cast_signed());
    }
    options
}

fn lock_error() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Could not open the local cluster mutation lock.",
    )
}

/// Nonzero time before the deadline on the executor's clock.
pub(crate) fn time_left(executor: &impl Executor, deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(executor.now())
        .filter(|time| !time.is_zero())
}

pub(crate) fn nap(executor: &impl Executor, until: Instant) -> Result<(), Error> {
    while let Some(wait) = time_left(executor, until) {
        executor.check_cancelled()?;
        executor.pause(wait.min(Duration::from_millis(50)));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    id: String,
    name: String,
    config: ContainerConfig,
    state: ContainerState,
    #[serde(default)]
    mounts: Vec<ContainerMount>,
    #[serde(default)]
    host_config: HostConfig,
    #[serde(default)]
    network_settings: NetworkSettings,
}

impl From<Container> for Member {
    fn from(container: Container) -> Self {
        Self {
            id: container.id,
            running: container.state.running,
            mounts: container
                .mounts
                .into_iter()
                .filter(|mount| mount.kind == "bind")
                .map(|mount| (mount.destination, mount.source))
                .collect(),
            published: container.host_config.published(),
        }
    }
}

/// The port settings of a container, which a stop keeps.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HostConfig {
    #[serde(default)]
    port_bindings: Option<BTreeMap<String, Option<Vec<PortBinding>>>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NetworkSettings {
    #[serde(default)]
    ports: Option<BTreeMap<String, Option<Vec<PortBinding>>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PortBinding {
    #[serde(default)]
    host_ip: String,
    host_port: String,
}

impl HostConfig {
    fn published(&self) -> BTreeMap<u16, u16> {
        self.port_bindings
            .iter()
            .flatten()
            .filter_map(|(port, bindings)| {
                let port = port.strip_suffix("/tcp")?.parse().ok()?;
                let host = bindings.as_ref()?.first()?.host_port.parse().ok()?;
                Some((port, host))
            })
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerConfig {
    labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerState {
    running: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerMount {
    #[serde(rename = "Type")]
    kind: String,
    source: String,
    destination: String,
}

#[derive(Deserialize, Serialize)]
struct KubeConfig {
    #[serde(rename = "apiVersion")]
    api_version: String,
    kind: String,
    #[serde(default)]
    clusters: Vec<NamedCluster>,
    #[serde(default)]
    contexts: Vec<NamedContext>,
    #[serde(default)]
    users: Vec<NamedUser>,
    #[serde(rename = "current-context", default)]
    current: String,
}

#[derive(Deserialize, Serialize)]
struct NamedCluster {
    name: String,
    cluster: ApiIdentity,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
struct ApiIdentity {
    server: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    certificate_authority_data: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    insecure_skip_tls_verify: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tls_server_name: Option<String>,
}

impl ApiIdentity {
    fn local_endpoint(&self) -> Option<SocketAddr> {
        self.socket().filter(|address| address.ip().is_loopback())
    }

    fn socket(&self) -> Option<SocketAddr> {
        if self.certificate_authority_data.is_empty()
            || self.insecure_skip_tls_verify
            || self.proxy_url.is_some()
            || self.tls_server_name.is_some()
        {
            return None;
        }
        self.server
            .strip_prefix("https://")
            .and_then(|address| address.parse::<SocketAddr>().ok())
    }
}

#[derive(Deserialize, Serialize)]
struct NamedContext {
    name: String,
    context: ContextRecord,
}

#[derive(Deserialize, Serialize)]
struct ContextRecord {
    cluster: String,
    user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct NamedUser {
    name: String,
    user: serde_json::Value,
}

fn only<T>(values: impl Iterator<Item = T>) -> Option<T> {
    let mut values = values;
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

impl KubeConfig {
    fn bind(
        mut self,
        name: String,
        endpoint: SocketAddr,
        server: String,
    ) -> Result<Context, Error> {
        self.restrict(&name)?;
        self.clusters
            .first_mut()
            .ok_or_else(context_error)?
            .cluster
            .server
            .clone_from(&server);
        let file = NamedTempFile::new().map_err(|_| context_error())?;
        serde_json::to_writer(file.as_file(), &self).map_err(|_| context_error())?;
        let cluster = self.clusters.pop().ok_or_else(context_error)?;
        let user = self.users.pop().ok_or_else(context_error)?.user;
        let namespace = self
            .contexts
            .pop()
            .ok_or_else(context_error)?
            .context
            .namespace;
        Ok(Context {
            file,
            name,
            cluster_name: cluster.name,
            server,
            endpoint,
            ca_data: cluster.cluster.certificate_authority_data,
            user,
            namespace,
        })
    }

    fn has_context(&self, name: &str) -> bool {
        self.contexts.iter().any(|context| context.name == name)
    }

    fn identity(&self, name: &str) -> Option<&ApiIdentity> {
        let context = only(self.contexts.iter().filter(|entry| entry.name == name))?;
        let cluster = only(
            self.clusters
                .iter()
                .filter(|entry| entry.name == context.context.cluster),
        )?;
        Some(&cluster.cluster)
    }

    fn restrict(&mut self, name: &str) -> Result<(), Error> {
        self.contexts.retain(|context| context.name == name);
        let context = only(self.contexts.iter()).ok_or_else(context_error)?;
        self.clusters
            .retain(|cluster| cluster.name == context.context.cluster);
        self.users.retain(|user| user.name == context.context.user);
        if self.clusters.len() != 1 || self.users.len() != 1 {
            return Err(context_error());
        }
        name.clone_into(&mut self.current);
        Ok(())
    }
}
