// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Guarded live provider for one bound cluster (FR-109 through FR-113, FR-160 and FR-162).

mod halt;
mod tunnel;
pub use tunnel::TunnelRevision;
mod watch;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ix_cluster::{
    Cluster, CommandRequest, DeploymentGuard, ErrorCode, Executor, KubernetesApi, Program,
    ReleaseDegraded, ReleaseState,
};
use ix_discovery::Namespace;
use ix_lifecycle::{EventSink, Transition};
use ix_marketplace::ArtifactDigest;
use ix_marketplace::lifecycle::ReceiptLease;
use ix_trace_rs::implements;
use serde_json::{Value, json};

pub use halt::{HaltOutcome, HaltReport, HaltRow, HaltTarget};

use crate::error::{conflict, unavailable};
use crate::gate::{self, Admission, KubeconfigPrivacy, Operation, Verdict};
use crate::kube::{Kube, content, job_state, object_version};
use crate::materialize::{self, Credentials};
use crate::plan::{UNREADABLE, is_settled};
use crate::render::Binding;
use crate::revision::{self, IMAGE_LABEL, INTENT_LABEL, Revision, RevisionState};
use crate::rollout::{self, RolloutDetail};
use crate::source_image;
use crate::{
    ApplyReport, ApplySession, Change, CredentialRequirement, CredentialSource, DeployCompletion,
    DeployError, DeployErrorCode, DeployState, DesiredRelease, EffectOwner, EffectSet, HelmUpgrade,
    ImageChange, Intent, ModulePlanError, ModuleReceipts, ObjectKey, ObjectObservation, Outcome,
    Plan, PreparedImage, ReleaseKey, ReleaseName, ReleaseObservation, ReleaseSubject, RenderMode,
    RenderScope, RestartEvidence, Rollout, WorkloadReport, plan_helm_effects, reconcile_workloads,
};

/// Longest time for one Helm command with all its hooks.
const HELM_LIMIT: Duration = Duration::from_mins(30);
/// Longest time that Helm waits for one hook.
const HOOK_LIMIT: &str = "10m";
const TICK: Duration = Duration::from_millis(80);

/// Work that a release currently performs.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DeployPhase {
    /// Build a source image and load it into the bound nodes.
    Image,
    /// Write the namespace and the managed Secrets.
    Secrets,
    /// Run the guarded Helm command.
    Install,
    /// Observe the rendered workloads.
    Readiness,
}

/// One observed step of a live operation.
#[derive(Clone, Debug)]
pub enum DeployEvent {
    /// One evidenced state transition on the guarded cluster.
    State(Transition<ReleaseSubject, Option<DeployState>>),
    /// A release entered a phase.
    Phase(ReleaseKey, DeployPhase),
    /// A workload changed its observed state.
    Workload {
        /// Release that renders the workload.
        release: ReleaseKey,
        /// Bundled child that renders it.
        child: Option<ReleaseName>,
        /// Exact workload.
        workload: ObjectKey,
        /// Present rollout state.
        rollout: Rollout,
        /// State of all workloads of the release, or of the child when there is one.
        state: ReleaseState,
    },
    /// A release reached its final outcome.
    ReleaseFinished(ReleaseKey, Outcome),
    /// One apply or halt reached its final result.
    Finished(DeployCompletion),
    /// A halt started with the uninstall of this release.
    Halting(ReleaseKey),
}

/// Receives the events of a live operation on the calling thread.
pub trait DeployProgress {
    /// Record one event.
    fn event(&mut self, event: DeployEvent);

    /// Refresh the presentation while a long operation runs.
    fn tick(&mut self) {}
}

impl EventSink<DeployEvent> for dyn DeployProgress + '_ {
    fn emit(&mut self, event: DeployEvent) {
        self.event(event);
    }
}

/// Limits of one live operation.
#[derive(Clone, Copy, Debug)]
pub struct LiveOptions {
    /// Workloads observed at the same time.
    pub watchers: NonZeroUsize,
    /// Longest time for the rollout of one workload.
    pub rollout: Duration,
}

/// Live writes, observations and credentials under one held cluster guard.
pub struct LiveSession<'a, 'c, E: Executor> {
    executor: &'a E,
    cluster: &'a Cluster<'c, E>,
    guard: &'a DeploymentGuard<'a>,
    kube: Kube<'a>,
    credentials: Credentials<'a>,
    progress: &'a mut dyn DeployProgress,
    options: LiveOptions,
    /// Verified major version of the Helm client.
    helm: Option<u64>,
    /// Verified image identity of each source release.
    images: BTreeMap<ReleaseKey, String>,
    receipts: Option<&'a dyn ModuleReceipts>,
    certificate_hosts: Option<&'a [String]>,
    certificate_timeout: Duration,
    certificate_warning: Option<String>,
    /// Current receipts of the module releases, until the first Helm command ran.
    leases: Vec<ReceiptLease<'a>>,
    /// Operations actually dispatched since the preceding observation.
    event_states: BTreeMap<ReleaseKey, DeployState>,
    /// Whether a guarded Helm command can start on this platform.
    privacy: KubeconfigPrivacy,
}

/// Verified objects that a [`LiveSession`] borrows for one operation.
pub struct LiveParts<'a, 'c, E: Executor> {
    /// Supervised provider processes.
    pub executor: &'a E,
    /// Selected cluster.
    pub cluster: &'a Cluster<'c, E>,
    /// Held mutation guard of that cluster.
    pub guard: &'a DeploymentGuard<'a>,
    /// Kubernetes API of the guarded context.
    pub api: &'a dyn KubernetesApi,
    /// Host credential sources.
    pub credentials: &'a mut dyn CredentialSource,
    /// Receiver of progress events.
    pub progress: &'a mut dyn DeployProgress,
    /// Receipt authority of the scope that planned the module releases.
    pub receipts: Option<&'a dyn ModuleReceipts>,
    /// Captured SAN host set for automatic certificate refresh after apply preflight.
    pub certificate_hosts: Option<&'a [String]>,
    /// Bound on the automatic certificate refresh.
    pub certificate_timeout: Duration,
}

impl<'a, 'c, E: Executor + Sync> LiveSession<'a, 'c, E> {
    /// Bind the live providers to one held guard.
    #[must_use]
    pub fn new(parts: LiveParts<'a, 'c, E>, options: LiveOptions) -> Self {
        let LiveParts {
            executor,
            cluster,
            guard,
            api,
            credentials,
            progress,
            receipts,
            certificate_hosts,
            certificate_timeout,
        } = parts;
        Self {
            executor,
            cluster,
            guard,
            kube: Kube::new(api),
            credentials: Credentials::new(credentials),
            progress,
            options,
            helm: None,
            images: BTreeMap::new(),
            receipts,
            leases: Vec::new(),
            certificate_hosts,
            certificate_timeout,
            certificate_warning: None,
            event_states: BTreeMap::new(),
            privacy: KubeconfigPrivacy::host(),
        }
    }

    /// Act as on a platform that cannot keep the temporary kubeconfig private.
    #[cfg(test)]
    pub(crate) const fn without_private_kubeconfig(&mut self) {
        self.privacy = KubeconfigPrivacy::Unavailable;
    }

    /// Take the sanitized warning from an automatic certificate refresh, if it failed.
    #[must_use]
    pub fn take_certificate_warning(&mut self) -> Option<String> {
        self.certificate_warning.take()
    }

    fn transition(&mut self, release: &ReleaseKey, from: Option<DeployState>, to: DeployState) {
        self.progress.emit(DeployEvent::State(Transition::new(
            ReleaseSubject {
                cluster: self.guard.deployment().identity().clone(),
                release: release.clone(),
            },
            from,
            Some(to),
        )));
    }

    /// Authorize the receipts of every module release again, before any effect.
    #[implements("FR-181-AC-9")]
    fn reauthorize(&self, plan: &Plan) -> Result<Vec<ReceiptLease<'a>>, DeployError> {
        let Some(receipts) = self.receipts else {
            return if plan
                .releases()
                .iter()
                .any(|release| release.authority.is_some())
            {
                Err(unavailable(
                    "A marketplace deployment requires the reauthorization of its receipt.",
                ))
            } else {
                Ok(Vec::new())
            };
        };
        plan.authorize(receipts).map_err(|error| match error {
            ModulePlanError::Deployment(error) => error,
            ModulePlanError::Lifecycle(error) => unavailable(format!(
                "The receipt of a planned module release is not current: {error}"
            )),
        })
    }

    /// Refuse a Helm client whose requests the gate does not support.
    #[implements("FR-160-AC-2")]
    fn check_helm(&mut self) -> Result<(), DeployError> {
        let args = ["version", "--short"].map(OsString::from);
        let output = self.helm_command(&args, self.guard.context().kubeconfig(), TIMEOUT)?;
        let major = std::str::from_utf8(&output)
            .ok()
            .and_then(|text| {
                text.trim()
                    .strip_prefix('v')?
                    .split_once('.')?
                    .0
                    .parse()
                    .ok()
            })
            .filter(|major| matches!(major, 3 | 4));
        if major.is_none() {
            return Err(unavailable("Apply and halt require Helm 3 or Helm 4."));
        }
        self.helm = major;
        Ok(())
    }

    fn helm_command(
        &self,
        args: &[OsString],
        config: &Path,
        timeout: Duration,
    ) -> Result<Vec<u8>, DeployError> {
        run_helm(self.executor, args, config, timeout)
    }

    fn revisions(&self, release: &ReleaseKey) -> Result<Vec<Revision>, DeployError> {
        let storage = revision::secret_key(release, 1)?.collection();
        let list = self
            .kube
            .list(&storage, Some(&revision::selector(release)))?;
        revision::observed(release, &list)
    }

    /// Run one Helm command through the request gate while progress stays live.
    #[implements("FR-160-AC-4", "FR-160-AC-7")]
    fn guarded(
        &mut self,
        admission: Admission<'_>,
        mut args: Vec<OsString>,
        previous: Option<DeployState>,
        active: DeployState,
    ) -> Result<Verdict, DeployError> {
        args.extend(["--timeout", HOOK_LIMIT].map(OsString::from));
        let (executor, kube) = (self.executor, self.kube);
        let context = self.guard.context().name();
        let key = admission.release.clone();
        let transition = Transition::new(
            ReleaseSubject {
                cluster: self.guard.deployment().identity().clone(),
                release: key.clone(),
            },
            previous,
            Some(active),
        );
        let dispatched = AtomicBool::new(false);
        let gated = supervised(self.progress, |events| {
            gate::run(kube.api(), admission, context, |config| {
                dispatched.store(true, Ordering::Relaxed);
                let _ = events.send(DeployEvent::State(transition));
                if active == DeployState::Halting {
                    let _ = events.send(DeployEvent::Halting(key.clone()));
                }
                run_helm(executor, &args, config, HELM_LIMIT)
            })
        });
        if dispatched.into_inner() {
            self.event_states.insert(key, active);
        }
        let (result, verdict) = gated?;
        match result {
            Err(error) if error.code().uncertain() => Err(error),
            _ if verdict.refused => Err(conflict(
                "Helm requested a write outside the admitted effects of the release.",
            )),
            _ if verdict.conflicted => Err(conflict(
                "The Kubernetes API refused an admitted write of the release.",
            )),
            Err(error) => Err(error),
            Ok(_) => Ok(verdict),
        }
    }

    /// Observe each object with its owner under the held guard.
    ///
    /// Helm marks its regular objects. It does not mark a hook, so a hook belongs to the
    /// release only when a revision of the release records it.
    #[implements("FR-112-AC-2", "FR-112-AC-3")]
    fn observe_objects<'k>(
        &self,
        release: &ReleaseKey,
        keys: impl IntoIterator<Item = &'k ObjectKey>,
        recorded_hooks: &BTreeSet<ObjectKey>,
    ) -> Result<Observed, DeployError> {
        let mut observed = Observed::default();
        for key in keys {
            if observed.states.contains_key(key) {
                continue;
            }
            let state = match self.kube.read(&key.path())? {
                None => ObjectObservation::Absent,
                Some(object) => {
                    let hook = recorded_hooks.contains(key)
                        && metadata(&object, "annotations", "helm.sh/hook").is_some();
                    observed.contents.insert(key.clone(), content(&object));
                    ObjectObservation::Present {
                        owner: (is_owned(release, &object) || hook)
                            .then(|| EffectOwner::Release(release.clone())),
                        version: object_version(&object)
                            .ok_or_else(|| unavailable("A live object has no version."))?,
                        failed_hook: hook && job_state(&object, "Failed"),
                    }
                }
            };
            observed.states.insert(key.clone(), state);
        }
        Ok(observed)
    }

    /// Admit every write of one apply from fresh observations.
    #[implements("FR-112-AC-2", "FR-112-AC-4")]
    fn admit(
        &self,
        release: &DesiredRelease,
        revisions: &[Revision],
    ) -> Result<Admitted, DeployError> {
        let scope = classified(release)?;
        let previous = match previous(revisions) {
            Some(revision) => Some(recorded(release.key(), revision, RenderMode::Upgrade)?),
            None => None,
        };
        let mut hooks = BTreeSet::new();
        if let Some(last) = revisions.last() {
            for mode in [RenderMode::Install, RenderMode::Upgrade] {
                let recorded = recorded(release.key(), last, mode)?;
                hooks.extend(
                    recorded
                        .objects()
                        .filter(|key| recorded.hook(key).is_some())
                        .cloned(),
                );
            }
        }
        let keys = scope
            .objects()
            .chain(previous.iter().flat_map(RenderScope::objects));
        let observed = self.observe_objects(release.key(), keys, &hooks)?;
        Ok(Admitted {
            effects: plan_helm_effects(release.key(), scope, previous.as_ref(), &observed.states)?,
            contents: observed.contents,
            previous,
        })
    }

    fn ensure_namespace(&self, namespace: &Namespace) -> Result<(), DeployError> {
        const COLLECTION: &str = "/api/v1/namespaces";
        let path = format!("{COLLECTION}/{namespace}");
        if self.kube.read(&path)?.is_some() {
            return Ok(());
        }
        let body = json!({
            "apiVersion": "v1", "kind": "Namespace",
            "metadata": {"name": namespace.as_str(), "labels": {"name": namespace.as_str()}},
        });
        match self.kube.create(COLLECTION, &body) {
            // Another writer may create the shared namespace first.
            Err(_) if self.kube.read(&path)?.is_some() => Ok(()),
            result => result.map(drop),
        }
    }

    fn write_secrets(&mut self, release: &DesiredRelease) -> Result<(), DeployError> {
        let changes = self.credentials.changes(self.kube, release)?;
        materialize::write(self.kube, changes)
    }

    /// The state of a deployed revision that the workloads of `scope` prove.
    ///
    /// A failed workload decides the state, also when another one cannot be read.
    #[implements("FR-210-AC-1")]
    fn workloads(
        &self,
        release: &ReleaseKey,
        scope: &RenderScope,
        revision: &Revision,
    ) -> Result<ReleaseState, DeployError> {
        let image = self.images.get(release);
        let mut failure = None;
        let states = scope
            .workloads()
            .map(|(workload, _)| {
                self.workload(workload, image, revision)
                    .unwrap_or_else(|error| {
                        failure.get_or_insert(error);
                        UNREADABLE
                    })
            })
            .collect::<Vec<_>>();
        let state = ReleaseState::of_workloads(states).unwrap_or(ReleaseState::Ready {});
        match failure {
            Some(error) if state == UNREADABLE => Err(error),
            _ => Ok(state),
        }
    }

    fn workload(
        &self,
        workload: &ObjectKey,
        image: Option<&String>,
        revision: &Revision,
    ) -> Result<ReleaseState, DeployError> {
        let degraded = |reason| ReleaseState::Degraded { reason };
        let Some(live) = self.kube.read(&workload.path())? else {
            return Ok(degraded(ReleaseDegraded::WorkloadFailed));
        };
        let restarted = image.is_none_or(|image| {
            rollout::restart_evidence(&live, revision.number, image, revision.image.as_deref())
                == RestartEvidence::Complete
        });
        if restarted {
            Ok(rollout::observe(self.kube, workload, &live)?.state())
        } else {
            Ok(degraded(ReleaseDegraded::WorkloadPending))
        }
    }

    /// Classify a release from its revisions and workloads, without a credential lookup.
    #[implements("FR-210-AC-1", "FR-210-AC-2", "FR-210-AC-5")]
    fn classify(
        &self,
        release: &DesiredRelease,
        revisions: &[Revision],
    ) -> Result<ReleaseObservation, DeployError> {
        let last = match revision::current(&release.chart_name, revisions) {
            Err(reason) => return Ok(ReleaseObservation::Unknown(reason)),
            Ok(None) => return Ok(ReleaseObservation::Absent),
            Ok(Some(last)) if last.state == RevisionState::Failed => {
                return Ok(ReleaseObservation::Failed);
            }
            Ok(Some(last)) => last,
        };
        let state = if last.intent == Some(release.intent()?) {
            self.workloads(release.key(), classified(release)?, last)?
        } else {
            ReleaseState::Degraded {
                reason: ReleaseDegraded::IntentDiffers,
            }
        };
        let degraded = match state {
            ReleaseState::Unknown { reason } => return Ok(ReleaseObservation::Unknown(reason)),
            ReleaseState::Degraded { reason } => Some(reason),
            ReleaseState::Absent {} | ReleaseState::Halted {} | ReleaseState::Ready {} => None,
        };
        Ok(ReleaseObservation::Deployed {
            revision: last.number,
            intent: last.intent,
            degraded,
        })
    }

    /// Read the revisions and the state of every planned release.
    ///
    /// Without a readable state the revisions are empty. An interruption ends the whole plan.
    #[implements("FR-210-AC-2")]
    fn states<'p>(&self, plan: &'p Plan) -> Result<Vec<Observation<'p>>, DeployError> {
        plan.releases()
            .iter()
            .map(|release| {
                let intent = release.intent()?;
                let observed = self.revisions(release.key()).and_then(|revisions| {
                    let state = self.classify(release, &revisions)?.state(intent);
                    Ok((revisions, state))
                });
                self.executor.check_cancelled().map_err(|_| {
                    DeployError::new(
                        DeployErrorCode::Interrupted,
                        "The observation of the releases was interrupted.",
                    )
                })?;
                let (revisions, state) = observed.unwrap_or((Vec::new(), UNREADABLE));
                Ok(Observation {
                    release,
                    intent,
                    revisions,
                    state,
                })
            })
            .collect()
    }
}

/// One planned release as the first observation of an apply found it.
struct Observation<'p> {
    release: &'p DesiredRelease,
    intent: Intent,
    revisions: Vec<Revision>,
    state: ReleaseState,
}

/// Objects of one release as the cluster holds them.
#[derive(Default)]
struct Observed {
    states: BTreeMap<ObjectKey, ObjectObservation>,
    /// Content of each object that exists.
    contents: BTreeMap<ObjectKey, Value>,
}

/// Writes that one apply may cause.
struct Admitted {
    effects: EffectSet,
    contents: BTreeMap<ObjectKey, Value>,
    /// Objects of the revision that the apply replaces.
    previous: Option<RenderScope>,
}

/// Value of one label or annotation.
fn metadata<'v>(object: &'v Value, group: &str, name: &str) -> Option<&'v str> {
    object
        .get("metadata")?
        .get(group)?
        .get(name)
        .and_then(Value::as_str)
}

/// Whether an object carries the marks that Helm gives the objects of this release.
pub(super) fn is_owned(release: &ReleaseKey, object: &Value) -> bool {
    metadata(object, "labels", "app.kubernetes.io/managed-by") == Some("Helm")
        && metadata(object, "annotations", "meta.helm.sh/release-name")
            == Some(release.name().as_str())
        && metadata(object, "annotations", "meta.helm.sh/release-namespace")
            == Some(release.namespace().as_str())
}

const TIMEOUT: Duration = Duration::from_secs(30);

fn run_helm(
    executor: &impl Executor,
    args: &[OsString],
    config: &Path,
    timeout: Duration,
) -> Result<Vec<u8>, DeployError> {
    let output = executor
        .execute(CommandRequest {
            program: Program::Helm,
            args,
            input: &[],
            docker_host: None,
            kubeconfig: Some(config.as_os_str()),
            timeout,
        })
        .map_err(|error| match error.code() {
            ErrorCode::Interrupted => DeployError::new(
                DeployErrorCode::Interrupted,
                "The Helm command was interrupted.",
            ),
            ErrorCode::Timeout => DeployError::new(
                DeployErrorCode::Indeterminate,
                "The Helm command did not finish before its deadline.",
            ),
            _ => DeployError::new(DeployErrorCode::Provider, "Helm could not be supervised."),
        })?;
    if output.code == Some(0) {
        Ok(output.stdout)
    } else {
        Err(DeployError::new(
            DeployErrorCode::Provider,
            "Helm reported a failure.",
        ))
    }
}

/// Run blocking work on another thread and keep the calling thread for its progress.
#[implements("FR-162-AC-1")]
fn supervised<T: Send>(
    progress: &mut dyn DeployProgress,
    work: impl FnOnce(&Sender<DeployEvent>) -> T + Send,
) -> T {
    thread::scope(|scope| {
        let (sender, events) = mpsc::channel();
        let worker = scope.spawn(move || work(&sender));
        loop {
            match events.recv_timeout(TICK) {
                Ok(event) => progress.event(event),
                Err(RecvTimeoutError::Timeout) => progress.tick(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        match worker.join() {
            Ok(value) => value,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

fn classified(release: &DesiredRelease) -> Result<&RenderScope, DeployError> {
    release
        .scope()
        .ok_or_else(|| unavailable("The release has no classified render."))
}

/// Revision whose objects the next Helm upgrade replaces.
fn previous(revisions: &[Revision]) -> Option<&Revision> {
    revisions
        .iter()
        .rfind(|revision| revision.state == RevisionState::Deployed)
        .or(revisions.last())
}

/// Classify the objects that one revision recorded for an operation.
fn recorded(
    release: &ReleaseKey,
    revision: &Revision,
    mode: RenderMode,
) -> Result<RenderScope, DeployError> {
    let grant = crate::grant::Grant::recorded(
        release,
        revision.record.chart(),
        revision.record.chart_version(),
    );
    let binding = Binding {
        release: release.clone(),
        workload: None,
        bundled: false,
        grant,
    };
    let mut scope = RenderScope::new(binding, mode);
    scope.collect(revision.record.documents().as_bytes())?;
    if grant == Some(crate::grant::Grant::OpenShell) {
        scope.require_whole_profile()?;
    }
    Ok(scope)
}

/// Label form of an image identity.
fn image_label(image: &ArtifactDigest) -> Result<String, DeployError> {
    let hex = image.as_str().trim_start_matches("sha256:");
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|start| u8::from_str_radix(hex.get(start..start + 2)?, 16).ok())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| unavailable("An image identity is not a digest."))?;
    Ok(format!("i{}i", URL_SAFE_NO_PAD.encode(bytes)))
}

impl<E: Executor + Sync> ApplySession for LiveSession<'_, '_, E> {
    fn context(&self) -> &str {
        self.guard.context().name()
    }

    fn apply_available(&self) -> Result<(), DeployError> {
        self.privacy.require()
    }

    #[implements(
        "FR-109-AC-2",
        "FR-110-AC-2",
        "FR-110-AC-6",
        "FR-112-AC-1",
        "FR-112-AC-4",
        "FR-113-AC-4",
        "FR-210-AC-2"
    )]
    fn preflight(
        &mut self,
        plan: &Plan,
    ) -> Result<BTreeMap<ReleaseKey, ReleaseState>, DeployError> {
        if plan.cluster() != self.guard.deployment().identity().to_string() {
            return Err(conflict("The plan belongs to another cluster instance."));
        }
        self.leases = self.reauthorize(plan)?;
        self.check_helm()?;
        let observed = self.states(plan)?;
        let states = observed
            .iter()
            .map(|observation| (observation.release.key().clone(), observation.state))
            .collect::<BTreeMap<_, _>>();
        if states
            .values()
            .any(|state| matches!(state, ReleaseState::Unknown { .. }))
        {
            return Ok(states);
        }
        for Observation {
            release,
            intent,
            revisions,
            ..
        } in &observed
        {
            if release.requires_local_build() && release.local_build.is_none() {
                return Err(unavailable(
                    "The load recipe of a source names no comparable image identity.",
                ));
            }
            materialize::check_owners(self.kube, release)?;
            let applied = revisions.last().and_then(|last| {
                last.intent
                    .filter(|_| last.state == RevisionState::Deployed)
            });
            if applied != Some(*intent) {
                self.admit(release, revisions)?;
            }
        }
        Ok(states)
    }

    fn credential_available(
        &mut self,
        requirement: &CredentialRequirement,
    ) -> Result<bool, DeployError> {
        self.credentials.available(self.kube, requirement)
    }

    #[implements("FR-120-AC-3")]
    fn preflight_complete(&mut self) -> Result<(), DeployError> {
        let Some(hosts) = self.certificate_hosts else {
            return Ok(());
        };
        match self.cluster.refresh_for_deployment_under_guard(
            self.guard,
            hosts,
            self.certificate_timeout,
        ) {
            Ok(None) => Ok(()),
            Err(error) if error.code() == ErrorCode::Interrupted => Err(DeployError::new(
                DeployErrorCode::Interrupted,
                error.to_string(),
            )),
            Ok(Some(error)) | Err(error) => {
                self.certificate_warning = Some(error.to_string());
                Ok(())
            }
        }
    }

    #[implements("FR-110-AC-1", "FR-110-AC-2", "FR-110-AC-6")]
    fn observe(&mut self, release: &DesiredRelease) -> Result<ReleaseObservation, DeployError> {
        let revisions = self.revisions(release.key())?;
        let mut observed = self.classify(release, &revisions)?;
        if let ReleaseObservation::Deployed {
            intent, degraded, ..
        } = &mut observed
            && *intent == Some(release.intent()?)
            && is_settled(*degraded)
            && !self.credentials.changes(self.kube, release)?.is_empty()
        {
            *degraded = Some(ReleaseDegraded::IntentDiffers);
        }
        Ok(observed)
    }

    #[implements("FR-110-AC-4", "FR-110-AC-5")]
    fn prepare_image(&mut self, release: &DesiredRelease) -> Result<PreparedImage, DeployError> {
        let key = release.key();
        self.progress
            .event(DeployEvent::Phase(key.clone(), DeployPhase::Image));
        let loaded = source_image::build_and_load(self.cluster, self.guard.deployment(), release)?;
        let image = image_label(&loaded.identity)?;
        let revisions = self.revisions(key)?;
        self.images.insert(key.clone(), image.clone());
        let mut change = ImageChange::Unchanged;
        if let Some(last) = revisions.last() {
            for (workload, _) in classified(release)?.workloads() {
                let restarted = self.kube.read(&workload.path())?.is_some_and(|live| {
                    rollout::restart_evidence(&live, last.number, &image, last.image.as_deref())
                        == RestartEvidence::Complete
                });
                if !restarted {
                    change = ImageChange::Changed;
                }
            }
        }
        Ok(PreparedImage {
            change,
            nodes: loaded.nodes,
        })
    }

    #[implements("FR-109-AC-2", "FR-112-AC-2", "FR-112-AC-5")]
    fn dispatch(
        &mut self,
        release: &DesiredRelease,
        change: Change,
        expected: ReleaseObservation,
        command: &HelmUpgrade,
    ) -> Result<(), DeployError> {
        self.privacy.require()?;
        let key = release.key();
        let revisions = self.revisions(key)?;
        let unchanged = match expected {
            ReleaseObservation::Absent => revisions.is_empty() && change == Change::Install,
            ReleaseObservation::Deployed { revision, .. } => {
                revisions.last().is_some_and(|last| last.number == revision)
            }
            ReleaseObservation::Failed => revisions
                .last()
                .is_some_and(|last| last.state == RevisionState::Failed),
            ReleaseObservation::Unknown(_) => false,
        };
        if !unchanged {
            return Err(conflict("The release changed after its observation."));
        }
        let intent = release.intent()?;
        let admitted = self.admit(release, &revisions)?;
        self.progress
            .event(DeployEvent::Phase(key.clone(), DeployPhase::Secrets));
        self.ensure_namespace(key.namespace())?;
        self.ensure_namespace(&release.workload_namespace)?;
        for namespace in classified(release)?.namespaces() {
            self.ensure_namespace(namespace)?;
        }
        self.write_secrets(release)?;
        let mut labels = format!("{INTENT_LABEL}={}", revision::intent_label(intent));
        if let Some(image) = self.images.get(key) {
            labels = format!("{labels},{IMAGE_LABEL}={image}");
        }
        let mut args = command.args().to_vec();
        args.extend(["--labels", &labels].map(OsString::from));
        if self.helm == Some(4) {
            args.push("--server-side=false".into());
        }
        self.progress
            .event(DeployEvent::Phase(key.clone(), DeployPhase::Install));
        let started = self.guarded(
            Admission {
                release: key,
                scope: classified(release)?,
                previous: admitted.previous.as_ref(),
                effects: admitted.effects,
                contents: admitted.contents,
                revisions,
                operation: Operation::Apply { intent },
            },
            args,
            Some(DeployState::Observed(expected.state(intent))),
            if change == Change::Install {
                DeployState::Creating
            } else {
                DeployState::Updating
            },
        );
        // The operation has started, so another change of the scope may proceed.
        self.leases.clear();
        started.map(drop)
    }

    #[implements("FR-107-AC-1", "FR-110-AC-3", "FR-162-AC-1")]
    fn finish(
        &mut self,
        release: &DesiredRelease,
        revision: u64,
        _images: ImageChange,
    ) -> Result<Vec<WorkloadReport>, DeployError> {
        self.privacy.require()?;
        let key = release.key();
        self.write_secrets(release)?;
        self.progress
            .event(DeployEvent::Phase(key.clone(), DeployPhase::Readiness));
        let revisions = self.revisions(key)?;
        let installed = revisions
            .last()
            .filter(|last| last.number == revision)
            .ok_or_else(|| conflict("The release changed after its observation."))?
            .image
            .clone();
        let scope = classified(release)?;
        let image = self.images.get(key).cloned();
        let (executor, kube, options) = (self.executor, self.kube, self.options);
        let reports = supervised(self.progress, |events| {
            let watcher = watch::Watcher {
                executor,
                kube,
                release: key,
                scope,
                revision,
                image: image.as_deref(),
                installed: installed.as_deref(),
                limit: options.rollout,
                events,
                reported: Mutex::default(),
                restart_eligible: Mutex::default(),
            };
            reconcile_workloads(&watcher, scope, image.is_some(), options.watchers)
        });
        if self.executor.check_cancelled().is_err() {
            return Err(DeployError::new(
                DeployErrorCode::Interrupted,
                "The rollout observation was interrupted.",
            ));
        }
        Ok(reports)
    }

    fn finished(&mut self, report: &ApplyReport) {
        if let Some(previous) = self.event_states.remove(&report.key) {
            self.transition(
                &report.key,
                Some(previous),
                DeployState::Observed(report.state),
            );
        }
        self.progress.event(DeployEvent::ReleaseFinished(
            report.key.clone(),
            report.outcome,
        ));
    }

    fn operation_finished(&mut self, result: Result<&[ApplyReport], DeployErrorCode>) {
        self.progress
            .emit(DeployEvent::Finished(DeployCompletion::Apply(
                result.map(<[_]>::to_vec),
            )));
    }
}

impl RolloutDetail {
    /// Whether the observation of this workload ends here.
    pub(crate) const fn is_final(self) -> bool {
        matches!(self, Self::Ready | Self::Failed(_))
    }
}
