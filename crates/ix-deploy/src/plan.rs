// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Ordered intent and observation-led recovery (FR-105, FR-109 through FR-111, FR-114).

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{Context, SHA256};
use ix_cluster::{ReleaseDegraded, ReleaseState, ReleaseUnknown};
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::error::{conflict, invalid, unavailable};
use crate::grant::Grant;
use crate::makefile::LoadedImages;
use crate::render::Binding;
use crate::{
    CredentialRequirement, DeployError, DeployErrorCode, EffectOwner, HelmUpgrade, NodeLoad,
    NodeLoadReport, ObjectKey, RenderMode, RenderScope, SecretContract, SecretDestination, Values,
    WorkloadReport, WorkloadState, admit_secrets,
};

/// A DNS-compatible Helm release name validated against Helm's length limit.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct ReleaseName(String);

impl ReleaseName {
    /// Validate a release name for use in local paths and Helm arguments.
    ///
    /// # Errors
    /// Returns an invalid-input diagnostic for a name outside the supported grammar.
    pub fn try_new(name: &str) -> Result<Self, DeployError> {
        Self::try_from(name.to_owned())
    }

    /// The native release name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReleaseName {
    type Error = DeployError;

    fn try_from(name: String) -> Result<Self, DeployError> {
        if name.len() > 53 || Namespace::try_new(&name).is_err() {
            return Err(invalid("Invalid Helm release name."));
        }
        Ok(Self(name))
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

/// Whether the selected source builds and loads its own images.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceBuild {
    /// The source declares no complete build and load pair.
    None,
    /// The load recipe names only the bound kind target.
    Bound,
    /// The load recipe could reach another cluster.
    Unbound,
}

/// Checkout inputs of a source build that IX runs itself.
pub(crate) struct LocalBuild {
    pub(crate) checkout: PathBuf,
    pub(crate) makefile: Vec<u8>,
    pub(crate) images: LoadedImages,
}

/// Exact staged chart inputs, validated values, and inter-release prerequisites.
pub struct DesiredRelease {
    pub(crate) key: ReleaseKey,
    pub(crate) chart_name: String,
    pub(crate) chart: PathBuf,
    pub(crate) staging: TempDir,
    pub(crate) layers: Vec<Values>,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) prerequisites: Vec<ReleaseKey>,
    pub(crate) site_path: Option<PathBuf>,
    pub(crate) source_build: SourceBuild,
    pub(crate) local_build: Option<LocalBuild>,
    pub(crate) refresh_dependencies: bool,
    pub(crate) source: bool,
    /// Objects that this release with this chart may hold beside its workload namespace.
    pub(crate) grant: Option<Grant>,
    pub(crate) provenance: String,
    pub(crate) workload_namespace: Namespace,
    pub(crate) child_rows: Vec<ChildPreview>,
    pub(crate) chart_identity: [u8; 32],
    pub(crate) secrets: Vec<SecretContract>,
    pub(crate) pull_secret: bool,
    pub(crate) pending_image: Option<crate::image::PendingImage>,
    pub(crate) scope: Option<RenderScope>,
    pub(crate) authority: Option<Box<dyn Any>>,
}

impl DesiredRelease {
    /// Exact namespaced target.
    #[must_use]
    pub const fn key(&self) -> &ReleaseKey {
        &self.key
    }

    /// Name that the selected chart declares for itself.
    #[must_use]
    pub fn chart_name(&self) -> &str {
        &self.chart_name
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
        !matches!(self.source_build, SourceBuild::None)
    }

    /// Classified render bound to this release, once the plan was prepared.
    #[must_use]
    pub const fn scope(&self) -> Option<&RenderScope> {
        self.scope.as_ref()
    }

    /// The host's exact marketplace handoff, for reauthorization at operation start.
    #[must_use]
    pub fn authority<T: 'static>(&self) -> Option<&T> {
        self.authority.as_deref()?.downcast_ref()
    }

    /// Authority for the documents that this release renders or recorded.
    #[implements("FR-19491-AC-4")]
    pub(crate) fn binding(&self) -> Binding {
        Binding {
            release: self.key.clone(),
            workload: Some(self.workload_namespace.clone()),
            bundled: !self.source,
            grant: self
                .grant
                .filter(|grant| self.authority.is_none() || *grant == Grant::OpenShell),
        }
    }

    /// Whether selected source dependencies require resolution before rendering.
    #[must_use]
    pub const fn requires_dependency_resolution(&self) -> bool {
        self.refresh_dependencies
    }

    /// Text that the last values layer with this path gives, unless it is empty.
    #[must_use]
    pub fn value_text(&self, path: &[&str]) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.text(path))
            .filter(|text| !text.is_empty())
    }

    /// Credential declarations scoped to the selected workload namespace.
    #[must_use]
    pub fn secret_contracts(&self) -> &[SecretContract] {
        &self.secrets
    }

    /// Shared pull Secret of the workload namespace, when a rendered pod uses it.
    pub(crate) fn pull_destination(&self) -> Result<Option<SecretDestination>, DeployError> {
        if !self.pull_secret {
            return Ok(None);
        }
        Ok(Some(SecretDestination {
            key: ObjectKey::try_new(
                "v1",
                "Secret",
                self.workload_namespace.clone(),
                "ghcr-creds",
            )?,
            owner: EffectOwner::Registry,
            keys: BTreeMap::from([(".dockerconfigjson".to_owned(), "ghcr".to_owned())]),
        }))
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
            &[u8::from(self.source), u8::from(self.requires_local_build())],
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

impl Intent {
    pub(crate) const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(crate) const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

/// Provider-confirmed evidence of one release.
#[derive(Clone, Copy)]
pub enum ReleaseObservation {
    /// The exact release was confirmed absent.
    Absent,
    /// One deployed revision with observed intent and workload readiness.
    Deployed {
        /// Helm release revision.
        revision: u64,
        /// Intent that this revision records, if it records one.
        intent: Option<Intent>,
        /// First observed reason that the release needs work.
        degraded: Option<ReleaseDegraded>,
    },
    /// A failed revision may be upgraded after its ownership is verified.
    Failed,
    /// Release authority, revision or result cannot be established.
    Unknown(ReleaseUnknown),
}

impl ReleaseObservation {
    /// The state of this release for the selected intent.
    #[must_use]
    #[implements("FR-210-AC-1", "FR-210-AC-2", "FR-210-AC-5")]
    pub fn state(self, selected: Intent) -> ReleaseState {
        let reason = match self {
            Self::Absent => return ReleaseState::Absent {},
            Self::Unknown(reason) => return ReleaseState::Unknown { reason },
            Self::Failed => ReleaseDegraded::HelmFailed,
            Self::Deployed { intent, .. } if intent != Some(selected) => {
                ReleaseDegraded::IntentDiffers
            }
            Self::Deployed { degraded: None, .. } => return ReleaseState::Ready {},
            Self::Deployed {
                degraded: Some(reason),
                ..
            } => reason,
        };
        ReleaseState::Degraded { reason }
    }
}

/// State of a release that no observation proves.
pub(crate) const UNREADABLE: ReleaseState = ReleaseState::Unknown {
    reason: ReleaseUnknown::Unreadable,
};

/// Whether no workload of a deployed release has work left.
pub(crate) const fn is_settled(degraded: Option<ReleaseDegraded>) -> bool {
    matches!(degraded, None | Some(ReleaseDegraded::ScaledToZero))
}

/// The state that an observation proves. A failed observation proves none.
#[implements("FR-210-AC-4")]
fn observed_state(
    observed: &Result<ReleaseObservation, DeployError>,
    intent: Intent,
) -> ReleaseState {
    observed
        .as_ref()
        .map_or(UNREADABLE, |observation| observation.state(intent))
}

/// Why an operation refuses a release whose state is not known.
#[implements("FR-110-AC-2", "FR-110-AC-6", "FR-161-AC-8", "FR-210-AC-3")]
pub(crate) fn refusal(key: &ReleaseKey, reason: ReleaseUnknown) -> DeployError {
    let name = key.name().as_str();
    match reason {
        ReleaseUnknown::OperationPending => DeployError::new(
            DeployErrorCode::Indeterminate,
            format!(
                "Release {name} has an unfinished revision. Run ix local halt {name} --namespace {} to remove it.",
                key.namespace(),
            ),
        ),
        ReleaseUnknown::ForeignOwner => {
            conflict(format!("Release {name} belongs to another chart."))
        }
        ReleaseUnknown::Unreadable => DeployError::new(
            DeployErrorCode::Indeterminate,
            format!("The state of release {name} cannot be read."),
        ),
    }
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
    /// Whether the recorded tunnel exposure adds values to this release.
    pub tunnel_values: bool,
}

/// An exact cluster selection and dependency-ordered invocation.
pub struct Plan {
    cluster: String,
    pub(crate) releases: Vec<DesiredRelease>,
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

    /// Required credentials of every release, in apply order.
    ///
    /// A key whose only source is a Secret that this plan produces is left out. The
    /// dependent release waits for its producer instead.
    ///
    /// # Errors
    /// Refuses conflicting Secret destinations.
    pub fn required_credentials(&self) -> Result<Vec<CredentialRequirement>, DeployError> {
        let destinations = self.secret_destinations(&BTreeSet::new())?;
        let produced = |requirement: &CredentialRequirement| {
            requirement.environment.is_empty()
                && requirement.source.as_ref().is_some_and(|(object, _)| {
                    destinations
                        .iter()
                        .any(|destination| destination.key == *object)
                })
        };
        let mut required = self
            .releases
            .iter()
            .flat_map(|release| &release.secrets)
            .flat_map(SecretContract::requirements)
            .filter(|requirement| !produced(requirement))
            .cloned()
            .collect::<Vec<_>>();
        for destination in &destinations {
            if destination.owner == EffectOwner::Registry {
                required.extend(destination.keys.keys().map(|key| CredentialRequirement {
                    secret: destination.key.clone(),
                    key: key.clone(),
                    environment: Vec::new(),
                    source: None,
                    prompt: None,
                }));
            }
        }
        Ok(required)
    }

    /// Produce a redacted plan or advisory comparison without invoking apply.
    ///
    /// # Errors
    /// Fails if a validated intent cannot be encoded for comparison.
    #[implements("FR-114-AC-1", "FR-114-AC-2", "FR-114-AC-3")]
    pub fn preview(
        &self,
        changes: Option<&BTreeMap<ReleaseKey, Change>>,
    ) -> Result<Vec<Preview>, DeployError> {
        self.releases
            .iter()
            .map(|release| {
                let change = changes.and_then(|changes| changes.get(&release.key).copied());
                let mut prerequisites = Vec::new();
                if release.requires_local_build() {
                    prerequisites.push("verified_local_build");
                }
                if release.source_build == SourceBuild::Unbound {
                    prerequisites.push("target_bound_image_load");
                }
                if release.refresh_dependencies {
                    prerequisites.push("resolved_chart_dependencies");
                }
                if release.pull_secret || !release.secrets.is_empty() {
                    prerequisites.push("scoped_deployment_credentials");
                }
                if release.pending_image.is_some() {
                    prerequisites.push("verified_helm_render");
                }
                Ok(Preview {
                    key: release.key.clone(),
                    change,
                    site_path: release.site_path.clone(),
                    provenance: release.provenance.clone(),
                    workload_namespace: release.workload_namespace.clone(),
                    children: if release.pending_image.is_none() {
                        release.child_rows.clone()
                    } else {
                        Vec::new()
                    },
                    prerequisites,
                    tunnel_values: false,
                })
            })
            .collect()
    }

    /// Bind each classified render to its release and derive the work it requires.
    pub(crate) fn bind_renders(
        mut self,
        mut rendered: BTreeMap<ReleaseKey, RenderScope>,
    ) -> Result<Self, DeployError> {
        let mut reserved = BTreeSet::new();
        for release in &mut self.releases {
            let Some(scope) = rendered.remove(&release.key) else {
                continue;
            };
            for object in scope.objects() {
                if !reserved.insert(object.clone()) {
                    return Err(conflict("Two releases render writes to the same resource."));
                }
            }
            if let Some(image) = release.pending_image.take() {
                image.bind(release, &scope)?;
            }
            release.scope = Some(scope);
        }
        self.secret_destinations(&reserved)?;
        Self::new(self.cluster, self.releases)
    }

    /// Add the last value layer of one release, before the plan is rendered.
    ///
    /// # Errors
    /// Refuses a release outside the plan, a rendered plan and a value that is not a mapping.
    #[implements("FR-129-AC-3")]
    pub fn add_values(
        &mut self,
        key: &ReleaseKey,
        values: &serde_json::Value,
    ) -> Result<(), DeployError> {
        let release = self
            .releases
            .iter_mut()
            .find(|release| release.key == *key && release.scope.is_none())
            .ok_or_else(|| invalid("The values name no release that can still change."))?;
        release
            .layers
            .push(Values::parse(values.to_string().as_bytes())?);
        Ok(())
    }

    pub(crate) fn map_releases(
        self,
        change: impl FnMut(DesiredRelease) -> Result<DesiredRelease, DeployError>,
    ) -> Result<Self, DeployError> {
        Ok(Self {
            cluster: self.cluster,
            releases: self
                .releases
                .into_iter()
                .map(change)
                .collect::<Result<_, _>>()?,
        })
    }

    /// Apply admitted actions through one bound provider session.
    ///
    /// The session owns the cluster mutation guard. Every planned release gets an outcome. While
    /// the state of one release is not known, no release is changed.
    ///
    /// # Errors
    /// Refuses the entire plan if its read-only preflight cannot establish authority
    /// or a required credential has no source.
    #[implements(
        "FR-109-AC-2",
        "FR-110-AC-1",
        "FR-110-AC-2",
        "FR-111-AC-1",
        "FR-111-AC-3",
        "FR-113-AC-1",
        "FR-120-AC-3",
        "FR-210-AC-2"
    )]
    pub fn apply(
        &self,
        provider: &mut impl ApplySession,
        continue_on_error: bool,
    ) -> Result<Vec<ApplyReport>, DeployError> {
        let result = self.apply_releases(provider, continue_on_error);
        provider.operation_finished(result.as_deref().map_err(DeployError::code));
        result
    }

    /// Finish every release with one failed report for a refusal before the preflight.
    fn refused(&self, provider: &mut impl ApplySession, error: &DeployError) -> Vec<ApplyReport> {
        self.releases
            .iter()
            .map(|release| {
                let mut report = ApplyReport::diagnostic(
                    release,
                    UNREADABLE,
                    Stage::Preflight,
                    error,
                    Outcome::Failed,
                );
                report.message = Some(error.to_string());
                provider.finished(&report);
                report
            })
            .collect()
    }

    fn apply_releases(
        &self,
        provider: &mut impl ApplySession,
        continue_on_error: bool,
    ) -> Result<Vec<ApplyReport>, DeployError> {
        if let Err(error) = provider.apply_available() {
            return Ok(self.refused(provider, &error));
        }
        if self.releases.iter().any(|release| release.scope.is_none()) {
            return Err(unavailable(
                "Every release requires a classified render before apply.",
            ));
        }
        if self
            .releases
            .iter()
            .any(|release| release.source_build == SourceBuild::Unbound)
        {
            return Err(unavailable(
                "A source image load does not select the bound cluster.",
            ));
        }
        let prepared = self
            .releases
            .iter()
            .map(|release| {
                Ok((
                    release.intent()?,
                    crate::helm::upgrade(release, provider.context())?,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let required = self.required_credentials()?;
        let observed = provider.preflight(self)?;
        let state =
            |release: &DesiredRelease| observed.get(&release.key).copied().unwrap_or(UNREADABLE);
        if self
            .releases
            .iter()
            .any(|release| matches!(state(release), ReleaseState::Unknown { .. }))
        {
            return Ok(self
                .releases
                .iter()
                .map(|release| {
                    let report = match state(release) {
                        ReleaseState::Unknown { reason } => {
                            ApplyReport::refused(release, Stage::Preflight, reason)
                        }
                        known => {
                            ApplyReport::new(release, known, Stage::Preflight, Outcome::Unstarted)
                        }
                    };
                    provider.finished(&report);
                    report
                })
                .collect());
        }
        for requirement in &required {
            if !provider.credential_available(requirement)? {
                return Err(unavailable(format!(
                    "Required key {} of Secret {} has no available source.",
                    requirement.key,
                    requirement.secret.qualified_name()
                )));
            }
        }
        provider.preflight_complete()?;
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
                ApplyReport::new(release, state(release), Stage::Preflight, Outcome::Blocked)
            } else if stopped {
                ApplyReport::new(
                    release,
                    state(release),
                    Stage::Preflight,
                    Outcome::Unstarted,
                )
            } else {
                apply_release(provider, release, intent, &command)
            };
            if report.outcome == Outcome::Unchanged {
                report.stage = Stage::Complete;
            }
            stopped |= report.diagnostic == Some(DeployErrorCode::Interrupted.as_str())
                || !continue_on_error && !report.outcome.succeeded();
            outcomes.insert(release.key.clone(), report.outcome);
            provider.finished(&report);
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
        destinations.extend(release.pull_destination()?);
    }
    admit_secrets(destinations, reserved)
}

fn classify(intent: Intent, current: ReleaseObservation) -> Change {
    match current {
        ReleaseObservation::Absent => Change::Install,
        ReleaseObservation::Failed => Change::Upgrade,
        ReleaseObservation::Deployed {
            intent: applied,
            degraded,
            ..
        } => {
            if applied != Some(intent) {
                Change::Upgrade
            } else if is_settled(degraded) {
                Change::Unchanged
            } else {
                Change::Observe
            }
        }
        ReleaseObservation::Unknown(_) => Change::Indeterminate,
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
            return ApplyReport::diagnostic(
                release,
                UNREADABLE,
                Stage::Observe,
                &error,
                Outcome::Indeterminate,
            );
        }
    };
    if let ReleaseObservation::Unknown(reason) = current {
        return ApplyReport::refused(release, Stage::Observe, reason);
    }
    let state = current.state(intent);
    let change = classify(intent, current);
    let mode = release.scope.as_ref().map(RenderScope::mode);
    if matches!(change, Change::Install | Change::Upgrade)
        && mode
            != Some(if change == Change::Install {
                RenderMode::Install
            } else {
                RenderMode::Upgrade
            })
    {
        return ApplyReport::diagnostic(
            release,
            state,
            Stage::Observe,
            &conflict("The release changed between absent and deployed after its render."),
            Outcome::Failed,
        );
    }
    let (images, nodes) = match load_images(provider, release, state) {
        Ok(loaded) => loaded,
        Err(report) => return *report,
    };
    let mut report = match change {
        Change::Unchanged if images == ImageChange::Unchanged => {
            ApplyReport::new(release, state, Stage::Complete, Outcome::Unchanged)
        }
        Change::Unchanged | Change::Observe => finish(provider, release, intent, current, images),
        Change::Indeterminate => {
            ApplyReport::new(release, state, Stage::Observe, Outcome::Indeterminate)
        }
        change @ (Change::Install | Change::Upgrade) => {
            let sent = provider.dispatch(release, change, current, command);
            ApplyReport {
                helm_started: true,
                ..settle(provider, release, intent, sent, images)
            }
        }
    };
    report.nodes = nodes;
    report
}

/// Build and load a source image, or report why Helm must not start.
fn load_images(
    provider: &mut impl ApplySession,
    release: &DesiredRelease,
    state: ReleaseState,
) -> Result<(ImageChange, Vec<NodeLoadReport>), Box<ApplyReport>> {
    if !release.requires_local_build() {
        return Ok((ImageChange::Unchanged, Vec::new()));
    }
    let prepared = provider.prepare_image(release).map_err(|error| {
        Box::new(ApplyReport::diagnostic(
            release,
            state,
            Stage::BuildLoad,
            &error,
            Outcome::Indeterminate,
        ))
    })?;
    let loaded = !prepared.nodes.is_empty()
        && prepared
            .nodes
            .iter()
            .all(|node| node.state == NodeLoad::Verified);
    if loaded {
        Ok((prepared.change, prepared.nodes))
    } else {
        Err(Box::new(ApplyReport {
            nodes: prepared.nodes,
            diagnostic: Some(DeployErrorCode::Indeterminate.as_str()),
            ..ApplyReport::new(release, state, Stage::BuildLoad, Outcome::Indeterminate)
        }))
    }
}

/// Decide a dispatched release from observed state, never from its reply alone.
#[implements("FR-109-AC-3", "FR-110-AC-1", "FR-110-AC-2", "FR-210-AC-4")]
fn settle(
    provider: &mut impl ApplySession,
    release: &DesiredRelease,
    intent: Intent,
    sent: Result<(), DeployError>,
    images: ImageChange,
) -> ApplyReport {
    let observed = provider.observe(release);
    let state = observed_state(&observed, intent);
    if let Ok(
        deployed @ ReleaseObservation::Deployed {
            revision,
            intent: Some(applied),
            degraded,
        },
    ) = observed
        && applied == intent
    {
        return match sent {
            Err(error) if error.code() == DeployErrorCode::Interrupted => {
                // An interruption permits no more work, so a restart may still be missing.
                let outcome = if is_settled(degraded) && images == ImageChange::Unchanged {
                    Outcome::Converged
                } else {
                    Outcome::Indeterminate
                };
                ApplyReport {
                    revision: Some(revision),
                    ..ApplyReport::diagnostic(release, state, Stage::Helm, &error, outcome)
                }
            }
            // A refused write leaves an object behind that the revision records.
            Err(error) if error.code() == DeployErrorCode::Conflict => ApplyReport {
                revision: Some(revision),
                ..ApplyReport::diagnostic(release, state, Stage::Helm, &error, Outcome::Failed)
            },
            _ => finish(provider, release, intent, deployed, images),
        };
    }
    match (observed, sent) {
        (Ok(ReleaseObservation::Absent | ReleaseObservation::Failed), Err(error))
            if !error.code().uncertain() =>
        {
            ApplyReport::diagnostic(release, state, Stage::Helm, &error, Outcome::Failed)
        }
        (_, Err(error)) | (Err(error), Ok(())) => {
            ApplyReport::diagnostic(release, state, Stage::Helm, &error, Outcome::Indeterminate)
        }
        _ => ApplyReport::new(release, state, Stage::Helm, Outcome::Indeterminate),
    }
}

fn finish(
    provider: &mut impl ApplySession,
    release: &DesiredRelease,
    intent: Intent,
    observed: ReleaseObservation,
    images: ImageChange,
) -> ApplyReport {
    let state = observed.state(intent);
    let ReleaseObservation::Deployed {
        revision, degraded, ..
    } = observed
    else {
        return ApplyReport::new(release, state, Stage::Observe, Outcome::Indeterminate);
    };
    let mut report = if is_settled(degraded) && images == ImageChange::Unchanged {
        ApplyReport::new(release, state, Stage::Complete, Outcome::Converged)
    } else {
        let finished = provider.finish(release, revision, images);
        // The workloads changed since the last observation.
        let last = observed_state(&provider.observe(release), intent);
        match finished {
            Ok(workloads) => {
                let outcome = readiness(release, &workloads);
                let reached = if outcome == Outcome::Converged {
                    Stage::Complete
                } else {
                    Stage::Readiness
                };
                ApplyReport {
                    workloads,
                    ..ApplyReport::new(release, last, reached, outcome)
                }
            }
            Err(error) => {
                let outcome = if error.code().uncertain() {
                    Outcome::Indeterminate
                } else {
                    Outcome::Failed
                };
                ApplyReport::diagnostic(release, last, Stage::Readiness, &error, outcome)
            }
        }
    };
    report.revision = Some(revision);
    report
}

/// Combine workload rows, treating a rendered workload without a row as unverified.
fn readiness(release: &DesiredRelease, reports: &[WorkloadReport]) -> Outcome {
    let state = |state| reports.iter().any(|report| report.state == state);
    let complete = release.scope.as_ref().is_some_and(|scope| {
        scope
            .workloads()
            .all(|(workload, _)| reports.iter().any(|report| report.workload == *workload))
    });
    if state(WorkloadState::Failed) {
        Outcome::Failed
    } else if !complete || state(WorkloadState::Indeterminate) {
        Outcome::Indeterminate
    } else {
        Outcome::Converged
    }
}

/// Whether a newly verified local image requires workload reconciliation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageChange {
    /// Exact image inputs match the already observed release intent.
    Unchanged,
    /// A different image is verified on all destination nodes.
    Changed,
}

/// Evidence of source image preparation for the observed target nodes.
pub struct PreparedImage {
    /// Whether the intended image differs from the release's observed image.
    pub change: ImageChange,
    /// Observation of each node that may run the workload.
    pub nodes: Vec<NodeLoadReport>,
}

/// Contract for an invocation that can guard live mutations and report authoritative observations.
pub trait ApplySession {
    /// Name of the only context in the provider's guarded client configuration.
    fn context(&self) -> &str;

    /// Check whether this provider can safely start guarded apply operations.
    ///
    /// Portable providers may keep the default. The live Kubernetes provider uses this
    /// boundary to refuse before preflight or any mutation when guarded Helm is unavailable.
    ///
    /// # Errors
    /// Returns the refusal that every release of the plan then reports.
    fn apply_available(&self) -> Result<(), DeployError> {
        Ok(())
    }

    /// Reobserve the bound target, reauthorize each handoff and verify all admitted effects.
    ///
    /// This runs before the first credential lookup and returns the observed state of every
    /// release. If one of them is not known, no other check is needed, because nothing starts.
    ///
    /// # Errors
    /// Returns a typed refusal without effects.
    fn preflight(&mut self, plan: &Plan)
    -> Result<BTreeMap<ReleaseKey, ReleaseState>, DeployError>;

    /// Check that a declared source can supply one required credential.
    ///
    /// This runs for every release before the first effect.
    ///
    /// # Errors
    /// Returns a typed failure when a source cannot be read.
    fn credential_available(
        &mut self,
        _requirement: &CredentialRequirement,
    ) -> Result<bool, DeployError> {
        Err(unavailable(
            "The deployment credential provider is unavailable.",
        ))
    }

    /// Finish read-only admission before a provider performs deployment prerequisites.
    ///
    /// # Errors
    /// Returns a typed refusal before the first release effect.
    fn preflight_complete(&mut self) -> Result<(), DeployError> {
        Ok(())
    }

    /// Observe one release under the same cluster guard.
    ///
    /// # Errors
    /// Returns unavailable or indeterminate provider evidence.
    fn observe(&mut self, release: &DesiredRelease) -> Result<ReleaseObservation, DeployError>;

    /// Capture or reuse the exact source build and verify its loaded image on each target node.
    ///
    /// # Errors
    /// Returns a typed refusal when the image or node observations are incomplete.
    fn prepare_image(&mut self, _release: &DesiredRelease) -> Result<PreparedImage, DeployError> {
        Err(unavailable(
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

    /// Receive the final report of each planned release in order.
    fn finished(&mut self, _report: &ApplyReport) {}

    /// Receive the terminal report or the stable code of a whole-plan refusal.
    fn operation_finished(&mut self, _result: Result<&[ApplyReport], DeployErrorCode>) {}

    /// Verify remaining workload effects for one confirmed Helm revision.
    ///
    /// Return one row for every rendered workload.
    ///
    /// # Errors
    /// Returns the failure without undoing verified effects.
    fn finish(
        &mut self,
        release: &DesiredRelease,
        revision: u64,
        images: ImageChange,
    ) -> Result<Vec<WorkloadReport>, DeployError>;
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
#[derive(Clone, Debug, Serialize)]
pub struct ApplyReport {
    /// Release selected by the validated plan.
    pub key: ReleaseKey,
    /// Stage that owns the final result.
    pub stage: Stage,
    /// Verifiable outcome.
    pub outcome: Outcome,
    /// State that was observed last.
    pub state: ReleaseState,
    /// Confirmed Helm revision, when available.
    pub revision: Option<u64>,
    /// Stable diagnostic code, when available.
    pub diagnostic: Option<&'static str>,
    /// Explanation of a refused release, with the command that recovers it.
    pub message: Option<String>,
    /// Whether Helm dispatch started during this invocation.
    pub helm_started: bool,
    /// Exact node outcomes when the release required local image preparation.
    pub nodes: Vec<NodeLoadReport>,
    /// Workload outcomes under the committed revision.
    pub workloads: Vec<WorkloadReport>,
}

impl fmt::Display for ApplyReport {
    #[implements("FR-111-AC-2", "FR-111-AC-3", "FR-111-AC-4", "FR-210-AC-3")]
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}/{}: {} at {}",
            self.key.namespace,
            self.key.name.as_str(),
            label(&self.outcome)?,
            label(&self.stage)?
        )?;
        if let Some(revision) = self.revision {
            write!(formatter, ", revision {revision}")?;
        }
        if let Some(diagnostic) = self.diagnostic {
            write!(formatter, ", {diagnostic}")?;
        }
        if !self.helm_started {
            formatter.write_str(", Helm not started")?;
        }
        write!(formatter, ", release {}", self.state)?;
        if let Some(message) = &self.message {
            write!(formatter, "\n  {message}")?;
        }
        for node in &self.nodes {
            write!(formatter, "\n  Node {}: {}", node.node, label(&node.state)?)?;
        }
        for row in &self.workloads {
            write!(
                formatter,
                "\n  {} {}: {}",
                row.workload.kind(),
                row.workload.qualified_name(),
                label(&row.state)?
            )?;
            if let Some(child) = &row.child {
                write!(formatter, " in {}", child.as_str())?;
            }
        }
        Ok(())
    }
}

/// Structured spelling of a unit enum, shared with the terminal report.
fn label(value: &impl Serialize) -> Result<String, fmt::Error> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => Ok(name),
        _ => Err(fmt::Error),
    }
}

impl ApplyReport {
    fn new(release: &DesiredRelease, last: ReleaseState, stage: Stage, outcome: Outcome) -> Self {
        Self {
            key: release.key.clone(),
            stage,
            outcome,
            state: last,
            revision: None,
            diagnostic: None,
            message: None,
            helm_started: false,
            nodes: Vec::new(),
            workloads: Vec::new(),
        }
    }

    /// Report a release that keeps its unknown state, because no effect can start from it.
    fn refused(release: &DesiredRelease, stage: Stage, reason: ReleaseUnknown) -> Self {
        let error = refusal(&release.key, reason);
        let outcome = match reason {
            ReleaseUnknown::ForeignOwner => Outcome::Failed,
            ReleaseUnknown::Unreadable | ReleaseUnknown::OperationPending => Outcome::Indeterminate,
        };
        Self {
            message: Some(error.to_string()),
            ..Self::diagnostic(
                release,
                ReleaseState::Unknown { reason },
                stage,
                &error,
                outcome,
            )
        }
    }

    fn diagnostic(
        release: &DesiredRelease,
        last: ReleaseState,
        stage: Stage,
        error: &DeployError,
        outcome: Outcome,
    ) -> Self {
        Self {
            diagnostic: Some(error.code().as_str()),
            ..Self::new(release, last, stage, outcome)
        }
    }
}
