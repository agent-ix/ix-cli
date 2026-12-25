// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Ordered intent and observation-led recovery (FR-105, FR-109 through FR-111, FR-114).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{Context, SHA256};
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::Serialize;
use tempfile::TempDir;

use crate::error::{conflict, invalid};
use crate::{
    DeployError, DeployErrorCode, EffectOwner, HelmUpgrade, ObjectKey, SecretContract,
    SecretDestination, Values, admit_secrets,
};

/// A DNS-compatible Helm release name validated against Helm's length limit.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ReleaseName(String);

impl ReleaseName {
    /// Validate a release name for use in local paths and Helm arguments.
    ///
    /// # Errors
    /// Returns an invalid-input diagnostic for a name outside the supported grammar.
    pub fn try_new(name: &str) -> Result<Self, DeployError> {
        if name.len() > 53 || Namespace::try_new(name).is_err() {
            return Err(invalid("Invalid Helm release name."));
        }
        Ok(Self(name.to_owned()))
    }

    /// The native release name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The exact namespaced release within the verified deployment cluster.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ReleaseKey {
    name: ReleaseName,
    namespace: Namespace,
}

impl ReleaseKey {
    /// Bind a validated release name and namespace.
    #[must_use]
    pub const fn new(name: ReleaseName, namespace: Namespace) -> Self {
        Self { name, namespace }
    }

    /// Release name on this cluster.
    #[must_use]
    pub const fn name(&self) -> &ReleaseName {
        &self.name
    }

    /// Namespace of Helm release storage and ordinary namespaced resources.
    #[must_use]
    pub const fn namespace(&self) -> &Namespace {
        &self.namespace
    }
}

/// Exact staged chart inputs, validated values, and inter-release prerequisites.
pub struct DesiredRelease {
    pub(crate) key: ReleaseKey,
    pub(crate) chart: PathBuf,
    pub(crate) staging: TempDir,
    pub(crate) layers: Vec<Values>,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) prerequisites: Vec<ReleaseKey>,
    pub(crate) site_path: Option<PathBuf>,
    pub(crate) source_build: bool,
    pub(crate) refresh_dependencies: bool,
    pub(crate) source: bool,
    pub(crate) provenance: String,
    pub(crate) workload_namespace: Namespace,
    pub(crate) child_rows: Vec<ChildPreview>,
    pub(crate) chart_identity: [u8; 32],
    pub(crate) secrets: Vec<SecretContract>,
    pub(crate) pull_secret: bool,
}

impl DesiredRelease {
    /// Exact namespaced target.
    #[must_use]
    pub const fn key(&self) -> &ReleaseKey {
        &self.key
    }

    /// Private, invocation-owned chart path for the provider.
    #[must_use]
    pub fn chart(&self) -> &Path {
        &self.chart
    }

    /// Requirements that must be ready before this release can apply.
    #[must_use]
    pub fn prerequisites(&self) -> &[ReleaseKey] {
        &self.prerequisites
    }

    /// Whether the selected source requires a verified local build and load.
    #[must_use]
    pub const fn requires_local_build(&self) -> bool {
        self.source_build
    }

    /// Whether selected source dependencies require resolution before rendering.
    #[must_use]
    pub const fn requires_dependency_resolution(&self) -> bool {
        self.refresh_dependencies
    }

    /// Credential declarations scoped to the selected workload namespace.
    #[must_use]
    pub fn secret_contracts(&self) -> &[SecretContract] {
        &self.secrets
    }

    /// Associate an observed release with this complete, private intent.
    ///
    /// # Errors
    /// Returns an invalid-input diagnostic if validated values cannot be encoded.
    pub fn intent(&self) -> Result<Intent, DeployError> {
        let mut digest = Context::new(&SHA256);
        add_part(&mut digest, &self.chart_identity);
        add_part(&mut digest, self.key.name.as_str().as_bytes());
        add_part(&mut digest, self.key.namespace.as_str().as_bytes());
        add_part(&mut digest, self.workload_namespace.as_str().as_bytes());
        for layer in &self.layers {
            add_part(&mut digest, &layer.yaml()?);
        }
        for (key, value) in &self.settings {
            add_part(&mut digest, key.as_bytes());
            add_part(&mut digest, value.as_bytes());
        }
        for secret in &self.secrets {
            add_part(&mut digest, secret.destination().key.name().as_bytes());
            for (key, reference) in &secret.destination().keys {
                add_part(&mut digest, key.as_bytes());
                add_part(&mut digest, reference.as_bytes());
            }
        }
        add_part(
            &mut digest,
            &[u8::from(self.source), u8::from(self.source_build)],
        );
        let mut bytes = [0; 32];
        bytes.copy_from_slice(digest.finish().as_ref());
        Ok(Intent(bytes))
    }
}

pub(crate) fn add_part(digest: &mut Context, bytes: &[u8]) {
    digest.update(&(bytes.len() as u64).to_be_bytes());
    digest.update(bytes);
}

/// Opaque equality evidence for desired intent. Reports never serialize it.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Intent([u8; 32]);

/// Provider-confirmed release state. A present release without matching intent is indeterminate.
#[derive(Clone, Copy)]
pub enum ReleaseObservation {
    /// The exact release was confirmed absent.
    Absent,
    /// One deployed revision with observed intent and workload readiness.
    Deployed {
        /// Helm release revision.
        revision: u64,
        /// Evidence of the intent applied to this revision, when available.
        intent: Option<Intent>,
        /// All expected and revision-matching workloads are ready.
        ready: bool,
    },
    /// A failed revision may be upgraded after its ownership is verified.
    Failed,
    /// Release authority, revision or result cannot be established.
    Unknown,
}

/// A prospective operation derived from current release state.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// The provider confirmed the release was absent.
    Install,
    /// The current owned revision differs from the desired intent.
    Upgrade,
    /// Helm intent matches, but post-install observation or repair is needed.
    Observe,
    /// The release and its workloads already match.
    Unchanged,
    /// Observation could not establish a safe decision.
    Indeterminate,
}

/// A child row from a verified umbrella package and optional advertised metadata.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ChildPreview {
    /// Chart name or alias identifying the child row.
    pub name: ReleaseName,
    /// Version or range declared by the verified umbrella chart.
    pub declared_version: Option<String>,
    /// Separate latest advertised version, if explicitly requested and known.
    pub advertised_version: Option<String>,
}

/// A value-free projection of a planned release.
#[derive(Debug, Serialize)]
pub struct Preview {
    /// Release in the selected cluster.
    pub key: ReleaseKey,
    /// Action when a live comparison was requested.
    pub change: Option<Change>,
    /// User-supplied site file path, when it is applied.
    pub site_path: Option<PathBuf>,
    /// Validated source or chart locator.
    pub provenance: String,
    /// Workload namespace for this release.
    pub workload_namespace: Namespace,
    /// Selected umbrella child rows, in declaration order.
    pub children: Vec<ChildPreview>,
    /// Capabilities requiring work or evidence before apply.
    pub prerequisites: Vec<&'static str>,
}

/// An exact cluster selection and dependency-ordered invocation.
pub struct Plan {
    cluster: String,
    releases: Vec<DesiredRelease>,
}

impl Plan {
    /// Compile a stable topological order and reject conflicting release inputs.
    ///
    /// # Errors
    /// Fails if any release collides, a dependency is missing or the graph has a cycle.
    #[implements("FR-105-AC-2", "FR-105-AC-3")]
    pub fn new(cluster: String, mut releases: Vec<DesiredRelease>) -> Result<Self, DeployError> {
        if cluster.is_empty() || releases.is_empty() {
            return Err(invalid(
                "A deployment needs a cluster and at least one release.",
            ));
        }
        let secrets = collect_destinations(&releases, &BTreeSet::new())?;
        let by_object = secrets
            .iter()
            .map(|secret| (&secret.key, secret))
            .collect::<BTreeMap<_, _>>();
        for release in &mut releases {
            for secret in &release.secrets {
                for source in secret.cluster_sources() {
                    let key = source.object()?;
                    let Some(producer) = by_object.get(&key) else {
                        continue;
                    };
                    if !producer.keys.contains_key(source.key()) {
                        return Err(conflict(
                            "A planned Secret producer cannot provide the declared key.",
                        ));
                    }
                    if let EffectOwner::Release(owner) = &producer.owner
                        && owner != &release.key
                        && !release.prerequisites.contains(owner)
                    {
                        release.prerequisites.push(owner.clone());
                    }
                }
            }
        }
        let mut unique = BTreeMap::new();
        let mut pending = Vec::new();
        for release in releases {
            let intent = release.intent()?;
            if let Some((previous, prerequisites)) = unique.get(&release.key) {
                if intent != *previous || &release.prerequisites != prerequisites {
                    return Err(conflict("Two selections conflict for one Helm release."));
                }
                continue;
            }
            unique.insert(release.key.clone(), (intent, release.prerequisites.clone()));
            pending.push(release);
        }
        let mut ordered = Vec::with_capacity(pending.len());
        let mut complete = BTreeSet::new();
        while !pending.is_empty() {
            let ready = pending.iter().position(|release| {
                release
                    .prerequisites
                    .iter()
                    .all(|key| complete.contains(key))
            });
            let Some(index) = ready else {
                return Err(conflict(
                    "Release dependencies contain a cycle or missing release.",
                ));
            };
            let release = pending.remove(index);
            complete.insert(release.key.clone());
            ordered.push(release);
        }
        Ok(Self {
            cluster,
            releases: ordered,
        })
    }

    /// Opaque identity supplied by the verified cluster provider.
    #[must_use]
    pub fn cluster(&self) -> &str {
        &self.cluster
    }

    /// Ordered release intents.
    #[must_use]
    pub fn releases(&self) -> &[DesiredRelease] {
        &self.releases
    }

    /// Collect and coalesce managed credentials after observing competing Secret writes.
    ///
    /// # Errors
    /// Refuses a destination reserved by a chart, Helm storage or an external owner.
    pub fn secret_destinations(
        &self,
        reserved: &BTreeSet<ObjectKey>,
    ) -> Result<Vec<SecretDestination>, DeployError> {
        collect_destinations(&self.releases, reserved)
    }

    /// Produce a redacted plan or advisory comparison without invoking apply.
    ///
    /// # Errors
    /// Fails if a validated intent cannot be encoded for comparison.
    #[implements("FR-114-AC-1", "FR-114-AC-2", "FR-114-AC-3")]
    pub fn preview(
        &self,
        mut observe: Option<&mut dyn FnMut(&DesiredRelease) -> ReleaseObservation>,
    ) -> Result<Vec<Preview>, DeployError> {
        self.releases
            .iter()
            .map(|release| {
                let change = if let Some(observe) = &mut observe {
                    Some(classify(release.intent()?, observe(release)))
                } else {
                    None
                };
                let mut prerequisites = Vec::new();
                if release.source_build {
                    prerequisites.push("verified_local_build");
                }
                if release.refresh_dependencies {
                    prerequisites.push("resolved_chart_dependencies");
                }
                if release.pull_secret || !release.secrets.is_empty() {
                    prerequisites.push("scoped_deployment_credentials");
                }
                Ok(Preview {
                    key: release.key.clone(),
                    change,
                    site_path: release.site_path.clone(),
                    provenance: release.provenance.clone(),
                    workload_namespace: release.workload_namespace.clone(),
                    children: release.child_rows.clone(),
                    prerequisites,
                })
            })
            .collect()
    }

    /// Apply admitted actions through one bound provider session.
    ///
    /// The session owns the cluster mutation guard. Every planned release gets an outcome.
    ///
    /// # Errors
    /// Refuses the entire plan if its read-only preflight cannot establish authority.
    #[implements(
        "FR-109-AC-2",
        "FR-110-AC-1",
        "FR-110-AC-2",
        "FR-111-AC-1",
        "FR-111-AC-3"
    )]
    pub fn apply(
        &self,
        provider: &mut impl ApplySession,
        continue_on_error: bool,
    ) -> Result<Vec<ApplyReport>, DeployError> {
        let prepared = self
            .releases
            .iter()
            .map(|release| Ok((release.intent()?, crate::helm::upgrade(release)?)))
            .collect::<Result<Vec<_>, _>>()?;
        provider.preflight(self)?;
        let mut outcomes = BTreeMap::new();
        let mut reports = Vec::with_capacity(self.releases.len());
        let mut stopped = false;
        for (release, (intent, command)) in self.releases.iter().zip(prepared) {
            let blocked = release.prerequisites.iter().any(|key| {
                outcomes
                    .get(key)
                    .is_none_or(|outcome: &Outcome| !outcome.succeeded())
            });
            let mut report = if blocked {
                ApplyReport::new(release, Stage::Preflight, Outcome::Blocked)
            } else if stopped {
                ApplyReport::new(release, Stage::Preflight, Outcome::Unstarted)
            } else {
                apply_release(provider, release, intent, &command)
            };
            if report.outcome == Outcome::Unchanged {
                report.stage = Stage::Complete;
            }
            stopped |= !continue_on_error && !report.outcome.succeeded();
            outcomes.insert(release.key.clone(), report.outcome);
            reports.push(report);
        }
        Ok(reports)
    }
}

fn collect_destinations(
    releases: &[DesiredRelease],
    reserved: &BTreeSet<ObjectKey>,
) -> Result<Vec<SecretDestination>, DeployError> {
    let mut destinations = Vec::new();
    for release in releases {
        destinations.extend(
            release
                .secrets
                .iter()
                .map(|secret| secret.destination().clone()),
        );
        if release.pull_secret {
            destinations.push(SecretDestination {
                key: ObjectKey::try_new(
                    "v1",
                    "Secret",
                    release.workload_namespace.clone(),
                    "ghcr-creds",
                )?,
                owner: EffectOwner::Registry,
                keys: BTreeMap::from([(".dockerconfigjson".to_owned(), "ghcr".to_owned())]),
            });
        }
    }
    admit_secrets(destinations, reserved)
}

fn classify(intent: Intent, current: ReleaseObservation) -> Change {
    match current {
        ReleaseObservation::Absent => Change::Install,
        ReleaseObservation::Failed => Change::Upgrade,
        ReleaseObservation::Deployed {
            intent: Some(applied),
            ready,
            ..
        } => {
            if applied != intent {
                Change::Upgrade
            } else if ready {
                Change::Unchanged
            } else {
                Change::Observe
            }
        }
        ReleaseObservation::Deployed { intent: None, .. } | ReleaseObservation::Unknown => {
            Change::Indeterminate
        }
    }
}

fn apply_release(
    provider: &mut impl ApplySession,
    release: &DesiredRelease,
    intent: Intent,
    command: &HelmUpgrade,
) -> ApplyReport {
    let current = match provider.observe(release) {
        Ok(current) => current,
        Err(error) => {
            return ApplyReport::diagnostic(release, Stage::Observe, error, Outcome::Indeterminate);
        }
    };
    let change = classify(intent, current);
    if change == Change::Indeterminate {
        return ApplyReport::new(release, Stage::Observe, Outcome::Indeterminate);
    }
    let images = if release.requires_local_build() {
        match provider.prepare_image(release) {
            Ok(images) => images,
            Err(error) => {
                return ApplyReport::diagnostic(
                    release,
                    Stage::BuildLoad,
                    error,
                    Outcome::Indeterminate,
                );
            }
        }
    } else {
        ImageChange::Unchanged
    };
    match change {
        Change::Unchanged if images == ImageChange::Unchanged => {
            ApplyReport::new(release, Stage::Complete, Outcome::Unchanged)
        }
        Change::Unchanged | Change::Observe => finish(provider, release, current, images),
        Change::Indeterminate => ApplyReport::new(release, Stage::Observe, Outcome::Indeterminate),
        change @ (Change::Install | Change::Upgrade) => {
            let sent = provider.dispatch(release, change, current, command);
            match (provider.observe(release), sent) {
                (
                    Ok(
                        observed @ ReleaseObservation::Deployed {
                            intent: Some(applied),
                            ..
                        },
                    ),
                    _,
                ) if applied == intent => finish(provider, release, observed, images),
                (Ok(ReleaseObservation::Absent | ReleaseObservation::Failed), Err(error)) => {
                    ApplyReport::diagnostic(release, Stage::Helm, error, Outcome::Failed)
                }
                _ => ApplyReport::new(release, Stage::Helm, Outcome::Indeterminate),
            }
        }
    }
}

fn finish(
    provider: &mut impl ApplySession,
    release: &DesiredRelease,
    observed: ReleaseObservation,
    images: ImageChange,
) -> ApplyReport {
    let ReleaseObservation::Deployed {
        revision, ready, ..
    } = observed
    else {
        return ApplyReport::new(release, Stage::Observe, Outcome::Indeterminate);
    };
    let mut report = if ready && images == ImageChange::Unchanged {
        ApplyReport::new(release, Stage::Complete, Outcome::Converged)
    } else {
        match provider.finish(release, revision, images) {
            Ok(()) => ApplyReport::new(release, Stage::Complete, Outcome::Converged),
            Err(error) => {
                let outcome = if error.code() == DeployErrorCode::Indeterminate {
                    Outcome::Indeterminate
                } else {
                    Outcome::Failed
                };
                ApplyReport::diagnostic(release, Stage::Readiness, error, outcome)
            }
        }
    };
    report.revision = Some(revision);
    report
}

/// Whether a newly verified local image requires workload reconciliation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageChange {
    /// Exact image inputs match the already observed release intent.
    Unchanged,
    /// A different image is verified on all destination nodes.
    Changed,
}

/// Contract for an invocation that can guard live mutations and report authoritative observations.
pub trait ApplySession {
    /// Reobserve the bound target, verify all admitted effects and resolve determinable credentials.
    ///
    /// # Errors
    /// Returns a typed refusal without effects.
    fn preflight(&mut self, plan: &Plan) -> Result<(), DeployError>;

    /// Observe one release under the same cluster guard.
    ///
    /// # Errors
    /// Returns unavailable or indeterminate provider evidence.
    fn observe(&mut self, release: &DesiredRelease) -> Result<ReleaseObservation, DeployError>;

    /// Capture or reuse the exact source build and verify its loaded image on each target node.
    ///
    /// # Errors
    /// Returns a typed refusal when the image or node observations are incomplete.
    fn prepare_image(&mut self, _release: &DesiredRelease) -> Result<ImageChange, DeployError> {
        Err(crate::error::unavailable(
            "The guarded source image provider is unavailable.",
        ))
    }

    /// Start the selected Helm effect through the provider's guarded write path.
    ///
    /// # Errors
    /// Returns a typed failure on incompatible expected state or provider failure.
    fn dispatch(
        &mut self,
        release: &DesiredRelease,
        change: Change,
        expected: ReleaseObservation,
        command: &HelmUpgrade,
    ) -> Result<(), DeployError>;

    /// Verify remaining workload effects for one confirmed Helm revision.
    ///
    /// # Errors
    /// Returns the failure without undoing verified effects.
    fn finish(
        &mut self,
        release: &DesiredRelease,
        revision: u64,
        images: ImageChange,
    ) -> Result<(), DeployError>;
}

/// Stage that owns a deployment outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Whole-plan and dependency checks.
    Preflight,
    /// Read of authoritative release or workload state.
    Observe,
    /// Source image build and per-node load.
    BuildLoad,
    /// One scoped Helm dispatch and its result observation.
    Helm,
    /// Workload convergence.
    Readiness,
    /// Observed successful end state.
    Complete,
}

/// Final classification for one release.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// A matching release was already healthy.
    Unchanged,
    /// Required effects and readiness were verified.
    Converged,
    /// A known operation failed.
    Failed,
    /// A declared prerequisite did not succeed.
    Blocked,
    /// Fail-fast left the action unstarted.
    Unstarted,
    /// Provider evidence did not establish the result.
    Indeterminate,
}

impl Outcome {
    /// Whether this outcome can satisfy a dependent release.
    #[must_use]
    pub const fn succeeded(self) -> bool {
        matches!(self, Self::Unchanged | Self::Converged)
    }
}

/// Redacted result for one planned release.
#[derive(Debug, Serialize)]
pub struct ApplyReport {
    /// Release selected by the validated plan.
    pub key: ReleaseKey,
    /// Stage that owns the final result.
    pub stage: Stage,
    /// Verifiable outcome.
    pub outcome: Outcome,
    /// Confirmed Helm revision, when available.
    pub revision: Option<u64>,
    /// Stable diagnostic code, when available.
    pub diagnostic: Option<&'static str>,
}

impl ApplyReport {
    fn new(release: &DesiredRelease, stage: Stage, outcome: Outcome) -> Self {
        Self {
            key: release.key.clone(),
            stage,
            outcome,
            revision: None,
            diagnostic: None,
        }
    }

    fn diagnostic(
        release: &DesiredRelease,
        stage: Stage,
        error: DeployError,
        outcome: Outcome,
    ) -> Self {
        Self {
            diagnostic: Some(error.code().as_str()),
            ..Self::new(release, stage, outcome)
        }
    }
}
