// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped lifecycle transitions and short authorization leases.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use ix_module::manifest::ManifestErrorCode;
use ix_module::protocol::Operation;
use ix_trace_rs::implements;
use serde_json::value::RawValue;

use super::artifact::{ArtifactLimits, Stage, mismatch, unsafe_artifact};
use super::authority::{RegisteredApproval, ungranted};
use super::events::{self, ModuleLifecycleEvent, ModulePhase};
use super::model::{
    Activation, ActivationId, Admission, AdmissionContext, ArtifactAccess, ArtifactOrigin,
    ArtifactProvider, ArtifactRequest, Authority, AuthorityRead, CommitPhase, ContributionBinding,
    FailurePoint, GenerationId, HistoryReason, LifecycleCause, LifecycleCode, LifecycleControl,
    LifecycleError, ModuleListing, Publication, Receipt, ReceiptId, ReceiptState, Result, TrustId,
    Uninterrupted, invalid, storage,
};
use super::store::{Snapshot, Store, scope_key};
use crate::execution::OperationGrant;
use crate::release::canonicalize_contributions;
use crate::{
    ArtifactDigest, ArtifactIdentity, CatalogRelease, ContributionKey, ContributionKind,
    ContributionName, InstallScope, LockedArtifact, ModuleId, ResolutionLock,
};

/// Exact scope and predecessor selected before operator approval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopePlan {
    scope: InstallScope,
    generation: GenerationId,
}

impl ScopePlan {
    /// Scope used by this lifecycle plan.
    #[must_use]
    pub fn scope(&self) -> &InstallScope {
        &self.scope
    }

    /// The committed state observed while planning.
    #[must_use]
    pub const fn generation(&self) -> GenerationId {
        self.generation
    }
}

/// Lifecycle action requested against previously retained receipts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiptAction {
    /// Explicitly reactivate the selected receipts.
    Rollback,
    /// Remove the selected receipts.
    Uninstall,
}

/// One selected receipt and what the planned action does to its module's activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceiptEffect {
    /// Exact requested receipt.
    pub receipt: ReceiptId,
    /// The retained artifact, or `None` when the scope no longer holds the receipt.
    pub artifact: Option<ArtifactIdentity>,
    /// Activation that ends when the action commits.
    pub ends: Option<ActivationId>,
}

/// Exact receipt operation presented to the host's approval provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceiptPlan {
    scope: ScopePlan,
    action: ReceiptAction,
    ids: Vec<ReceiptId>,
    effects: Vec<ReceiptEffect>,
}

impl ReceiptPlan {
    /// Returns the approved scope and expected predecessor.
    #[must_use]
    pub fn scope(&self) -> &ScopePlan {
        &self.scope
    }

    /// Returns the exact requested action.
    #[must_use]
    pub fn action(&self) -> ReceiptAction {
        self.action
    }

    /// Returns the canonical exact receipt selection.
    #[must_use]
    pub fn ids(&self) -> &[ReceiptId] {
        &self.ids
    }

    /// Returns the effect on each selected receipt, in selection order.
    #[must_use]
    pub fn effects(&self) -> &[ReceiptEffect] {
        &self.effects
    }

    /// Records the operator's decision after presentation by the host.
    ///
    /// # Errors
    /// Returns `approval_required` when selection is empty or approval is declined.
    pub fn authorize(&self, approve: impl FnOnce(&Self) -> bool) -> Result<ReceiptApproval> {
        if self.ids.is_empty() || !approve(self) {
            return Err(approval_required());
        }
        Ok(ReceiptApproval(self.clone()))
    }
}

/// Approval bound to one retained-receipt action, scope, generation and selection.
pub struct ReceiptApproval(ReceiptPlan);

/// Exact install or link selection presented to the host's approval provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallPlan {
    origins: BTreeMap<ModuleId, crate::ModuleOrigin>,
    assignments: Vec<crate::RootAssignment>,
    registrations: BTreeMap<ModuleId, [u8; 32]>,
    reviews: BTreeMap<ModuleId, crate::ReviewRecord>,
    scope: ScopePlan,
    lock: ResolutionLock,
    activate: bool,
    origin: ArtifactOrigin,
    bundled: bool,
}

impl InstallPlan {
    /// Refuse a plan without exact provenance for every artifact, before trust or staging.
    ///
    /// # Errors
    /// Returns `release_metadata_unavailable` for a catalog artifact without a registration,
    /// and `approval_required` for provenance that contradicts the origin of its artifact.
    #[implements("FR-060-AC-7")]
    pub fn check_provenance(&self) -> Result<()> {
        self.requests()
            .try_for_each(|request| self.check_request(request))
    }

    fn check_request(&self, request: ArtifactRequest<'_>) -> Result<()> {
        let linked = matches!(request.origin, ArtifactOrigin::Link { .. });
        if linked != (request.identity.source.as_str() == crate::official::LINK_SOURCE_ID) {
            return Err(approval_required());
        }
        let module = &request.identity.module;
        let party = self.party(request.identity);
        let registration = self.registration(module);
        let assigned = self.assignments.iter().any(|item| &item.module == module);
        match request.origin {
            ArtifactOrigin::Catalog => {
                if registration.is_none() {
                    return Err(super::artifact::metadata_missing());
                }
                if party == crate::ModuleOrigin::Linked
                    || (party == crate::ModuleOrigin::FirstParty
                        && module.publisher() != crate::OFFICIAL_PUBLISHER)
                    || (assigned
                        && (party != crate::ModuleOrigin::FirstParty
                            || request.identity.source.as_str() == crate::OFFICIAL_SOURCE_ID))
                {
                    return Err(approval_required());
                }
            }
            ArtifactOrigin::Link { .. } => {
                if party != crate::ModuleOrigin::Linked
                    || registration.is_some()
                    || self.review(module).is_some()
                    || assigned
                {
                    return Err(approval_required());
                }
            }
        }
        Ok(())
    }

    pub(super) fn approved_catalog_requests<'a>(
        &'a self,
        approval: &InstallApproval,
    ) -> Result<impl Iterator<Item = (ArtifactRequest<'a>, Option<RegisteredApproval>)> + 'a> {
        if approval.0 != *self {
            return Err(approval_required());
        }
        self.check_provenance()?;
        Ok(self
            .requests()
            .map(move |request| (request, self.registered_approval(request.identity))))
    }

    /// Scope and predecessor covered by approval.
    #[must_use]
    pub fn scope(&self) -> &ScopePlan {
        &self.scope
    }

    /// Root-specific grants included in the approval.
    #[must_use]
    #[implements("FR-200-AC-7")]
    pub fn assignments(&self) -> &[crate::RootAssignment] {
        &self.assignments
    }

    /// Complete exact closure presented for approval.
    #[must_use]
    pub fn lock(&self) -> &ResolutionLock {
        &self.lock
    }

    /// Every planned artifact with the provenance that needs operator trust.
    pub fn requests(&self) -> impl Iterator<Item = ArtifactRequest<'_>> {
        self.lock.artifacts().iter().map(|node| {
            let linked = self.lock.roots().contains(&node.identity().module);
            ArtifactRequest {
                scope: &self.scope.scope,
                identity: node.identity(),
                origin: if linked {
                    &self.origin
                } else {
                    &ArtifactOrigin::Catalog
                },
            }
        })
    }

    /// Attribution bound to the exact approved registration.
    #[must_use]
    #[implements("FR-202-AC-1", "FR-202-AC-5")]
    pub fn party(&self, identity: &ArtifactIdentity) -> crate::ModuleOrigin {
        self.origins
            .get(&identity.module)
            .map_or_else(|| identity.origin(), |party| *party)
    }

    /// Review supplied for this exact module during planning.
    #[must_use]
    #[implements("FR-202-AC-1")]
    pub fn review(&self, module: &ModuleId) -> Option<&crate::ReviewRecord> {
        self.reviews.get(module)
    }

    /// Returns the exact source registration fingerprint presented for this module.
    #[must_use]
    pub fn registration_fingerprint(&self, module: &ModuleId) -> Option<String> {
        self.registration(module)
            .map(|binding| format!("sha256:{}", hex::encode(binding)))
    }

    fn registration(&self, module: &ModuleId) -> Option<&[u8; 32]> {
        self.registrations.get(module)
    }

    fn registered_approval(&self, identity: &ArtifactIdentity) -> Option<RegisteredApproval> {
        let module = &identity.module;
        Some(RegisteredApproval {
            registration: *self.registration(module)?,
            party: self.party(identity),
            review: self.review(module).cloned(),
            assignments: assignments_for(self, module),
        })
    }

    /// Confirms that current authority covers the exact planned request and registration.
    ///
    /// # Errors
    /// Refuses requests outside the plan or lacking current authority.
    pub fn authorization(
        &self,
        authority: &dyn AuthorityRead,
        request: ArtifactRequest<'_>,
    ) -> Result<TrustId> {
        let exact = self.requests().find(|planned| {
            planned.scope == request.scope
                && planned.identity == request.identity
                && planned.origin == request.origin
        });
        let planned = exact.ok_or_else(approval_required)?;
        self.check_request(planned)?;
        current_authorization(
            authority,
            planned,
            self.registered_approval(planned.identity).as_ref(),
        )
    }

    /// Whether the installed receipts are to become active.
    #[must_use]
    pub const fn activates(&self) -> bool {
        self.activate
    }

    /// Provenance covered by the approval.
    #[must_use]
    pub fn origin(&self) -> &ArtifactOrigin {
        &self.origin
    }

    /// Records the host's decision about this exact plan, after presentation.
    ///
    /// # Errors
    /// Returns `approval_required` if the host's operator declines.
    pub fn authorize(&self, approve: impl FnOnce(&Self) -> bool) -> Result<InstallApproval> {
        if !approve(self) {
            return Err(approval_required());
        }
        Ok(InstallApproval(self.clone()))
    }
}

/// Host approval bound to one install action, scope, predecessor and lock.
pub struct InstallApproval(InstallPlan);

/// Private sealed candidate created for an explicit local link.
pub struct LinkCandidate {
    directory: PathBuf,
    scope: InstallScope,
    stage: Stage,
}

impl LinkCandidate {
    /// Exact digest of the captured tree.
    #[must_use]
    pub fn digest(&self) -> &ArtifactDigest {
        &self.stage.seal
    }

    /// Canonical local provenance distinct from the immutable content.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Sealed staging path for inert inspection by the canonical contract.
    #[must_use]
    pub fn captured_content(&self) -> PathBuf {
        self.stage.content()
    }
}

/// Pin holding the immutable verified object after an operation starts.
pub struct ArtifactPin {
    _guard: super::store::ContentGuard,
    path: PathBuf,
}

impl ArtifactPin {
    /// The retained content directory while this pin is live.
    #[must_use]
    pub fn content(&self) -> &Path {
        &self.path
    }
}

/// Short authorization lease with a separate content pin for a selected operation.
pub struct ReceiptLease<'a> {
    authority: Box<dyn AuthorityRead + 'a>,
    store: &'a Store,
    gate: File,
    pin: ArtifactPin,
}

impl ReceiptLease<'_> {
    /// Starts the operation under current authority and transfers the content pin.
    ///
    /// # Errors
    /// Refuses a displaced scope or authority lease before calling the consumer,
    /// or returns the consumer's start error.
    #[implements("FR-064-AC-5", "FR-130-AC-8")]
    pub fn start<T>(
        self,
        start: impl FnOnce(&ArtifactPin) -> Result<T>,
    ) -> Result<(T, ArtifactPin)> {
        self.store.confirm_reader(&self.gate)?;
        self.authority.confirm_current()?;
        let output = start(&self.pin)?;
        Ok((output, self.pin))
    }
}

/// Installer composed from host-owned trust, artifact and canonical admission providers.
pub struct Installer<'a, A: Admission> {
    store: Store,
    artifacts: &'a dyn ArtifactProvider,
    authority: &'a dyn Authority,
    admission: Option<&'a A>,
    reservations: &'a BTreeSet<String>,
    limits: ArtifactLimits,
}

impl<'a, A: Admission> Installer<'a, A> {
    /// Binds the lifecycle to an independently selected scope and host providers.
    ///
    /// # Errors
    /// Returns a state error if the scope cannot be encoded.
    pub fn new(
        scope: InstallScope,
        artifacts: &'a dyn ArtifactProvider,
        authority: &'a dyn Authority,
        admission: Option<&'a A>,
        reservations: &'a BTreeSet<String>,
        limits: ArtifactLimits,
    ) -> Result<Self> {
        Ok(Self {
            store: Store::new(scope)?,
            artifacts,
            authority,
            admission,
            reservations,
            limits,
        })
    }

    /// Observes the current generation for the selected scope.
    ///
    /// # Errors
    /// Returns a typed state or pending publication condition.
    pub fn scope_plan(&self) -> Result<ScopePlan> {
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        Ok(ScopePlan {
            scope: self.store.scope().clone(),
            generation: snapshot.id,
        })
    }

    /// Plans an action on exact receipts and its effects at the current generation.
    ///
    /// # Errors
    /// Returns a typed state or pending publication condition.
    #[implements("FR-115-AC-5")]
    pub fn receipt_plan(&self, action: ReceiptAction, ids: &[ReceiptId]) -> Result<ReceiptPlan> {
        super::switch::check_admission::<A>(self.store.scope().state_root())?;
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let mut ids = ids.to_owned();
        ids.sort_unstable();
        ids.dedup();
        let effects = ids
            .iter()
            .map(|id| {
                let receipt = snapshot.receipt(*id);
                let ends = receipt.and_then(|receipt| {
                    snapshot.active.iter().find(|active| match action {
                        ReceiptAction::Rollback => active.module == receipt.artifact.module,
                        ReceiptAction::Uninstall => active.receipt == receipt.id,
                    })
                });
                ReceiptEffect {
                    receipt: *id,
                    artifact: receipt.map(|receipt| receipt.artifact.clone()),
                    ends: ends.map(|active| active.id),
                }
            })
            .collect();
        Ok(ReceiptPlan {
            scope: ScopePlan {
                scope: self.store.scope().clone(),
                generation: snapshot.id,
            },
            action,
            ids,
            effects,
        })
    }

    /// Adds to `ids` every receipt that contributes only bundles and needs one of them.
    ///
    /// A bundle stands for its exact set, so it cannot outlive a member.
    ///
    /// # Errors
    /// Returns a typed state failure when the scope cannot be read.
    #[implements("FR-187-AC-3")]
    pub fn with_dependent_bundles(&self, ids: &[ReceiptId]) -> Result<Vec<ReceiptId>> {
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let mut selected = ids.to_owned();
        loop {
            let mut found = Vec::new();
            for receipt in &snapshot.receipts {
                let needs = receipt
                    .dependencies
                    .iter()
                    .any(|(_, dependency)| selected.contains(dependency));
                if !needs || selected.contains(&receipt.id) {
                    continue;
                }
                let node = locked_node(receipt, self.store.scope())?;
                let contributions = node.contributions();
                if !contributions.is_empty()
                    && contributions
                        .iter()
                        .all(|item| item.key.kind == ContributionKind::Bundle)
                {
                    found.push(receipt.id);
                }
            }
            if found.is_empty() {
                return Ok(selected);
            }
            selected.extend(found);
        }
    }

    /// Takes an explicit immutable snapshot of a development directory.
    ///
    /// # Errors
    /// Returns a typed artifact or storage condition for an unfit candidate.
    pub fn capture_link(
        &self,
        directory: &Path,
        control: &dyn LifecycleControl,
    ) -> Result<LinkCandidate> {
        let _publication = super::switch::for_admission::<A>(self.store.scope().state_root())?;
        self.require_admission()?;
        cancellation(control)?;
        let directory = directory.canonicalize().map_err(|_| unsafe_artifact())?;
        if self
            .store
            .scope()
            .state_root()
            .join("module-lifecycle")
            .starts_with(&directory)
            || directory.starts_with(self.store.scope().state_root().join("module-lifecycle"))
        {
            return Err(unsafe_artifact());
        }
        let stage = Stage::link(&self.store.stage_directory()?, &directory, self.limits)?;
        control
            .checkpoint(FailurePoint::Staged)
            .map_err(|_| storage())?;
        cancellation(control)?;
        Ok(LinkCandidate {
            directory,
            scope: self.store.scope().clone(),
            stage,
        })
    }

    /// Plans an install or a link against the current generation.
    ///
    /// # Errors
    /// Refuses a mismatched lock or link snapshot, or unavailable committed state.
    #[implements("FR-202-AC-1")]
    pub fn plan(
        &self,
        lock: ResolutionLock,
        activate: bool,
        link: Option<&LinkCandidate>,
    ) -> Result<InstallPlan> {
        self.plan_against(lock, activate, link, None)
    }

    /// Plans catalog activation against the generation used for update selection.
    ///
    /// Use the same [`ScopePlan`] from [`Self::list_snapshot`] for every
    /// resolution attempt, including retries that hold incompatible modules.
    /// Selection and operator interaction run outside the publication lock.
    ///
    /// # Errors
    /// Returns `scope_changed` if the selection belongs to another scope or
    /// generation, or propagates the normal install planning error.
    #[implements("FR-062-AC-3")]
    pub fn plan_update(&self, baseline: &ScopePlan, lock: ResolutionLock) -> Result<InstallPlan> {
        self.plan_against(lock, true, None, Some(baseline))
    }

    /// Whether an operator's approval of `release` in advance covers this exact plan.
    ///
    /// The approval names only the root. The distribution must therefore carry every artifact,
    /// and the plan must be a first installation or change nothing. A first installation is
    /// verified in full here, so that a plan that cannot be installed is not approved.
    ///
    /// # Errors
    /// Returns a typed failure if the committed state or its authority cannot be read.
    #[implements("FR-060-AC-11", "FR-060-AC-12", "FR-060-AC-13", "FR-187-AC-2")]
    pub fn approved_in_advance(
        &self,
        plan: &InstallPlan,
        release: &crate::ApprovedRelease,
    ) -> Result<bool> {
        if !plan.bundled || !plan.assignments.is_empty() || !release.covers(&plan.lock) {
            return Ok(false);
        }
        {
            let authority = self.authority.read()?;
            let gate = self.store.read_guard()?;
            let snapshot = self.snapshot(gate.is_some())?;
            stale(snapshot.id, &plan.scope)?;
            if self
                .install_retry(plan, &snapshot, None, authority.as_ref())?
                .is_some()
            {
                return Ok(true);
            }
            if !self.installs_first(plan, &snapshot, authority.as_ref())? {
                return Ok(false);
            }
        }
        let admission = self.require_admission()?;
        Ok(plan.lock.artifacts().iter().all(|node| {
            let request = self.request(node.identity(), &ArtifactOrigin::Catalog);
            let access = ArtifactAccess::Offline;
            self.candidate(plan, node, request, None, access, admission, &Uninterrupted)
                .is_ok()
        }))
    }

    /// Whether the scope holds no module of the plan, no scope holds one whose trust was
    /// withdrawn, and no other module owns a planned command.
    #[implements("FR-060-AC-12")]
    fn installs_first(
        &self,
        plan: &InstallPlan,
        snapshot: &Snapshot,
        authority: &dyn AuthorityRead,
    ) -> Result<bool> {
        let planned = |receipt: &Receipt| {
            let mut nodes = plan.lock.artifacts().iter();
            nodes.any(|node| node.identity().module == receipt.artifact.module)
        };
        if snapshot.receipts.iter().any(planned) {
            return Ok(false);
        }
        for (scope, receipt) in self.store.retained_receipts()? {
            let request = ArtifactRequest {
                scope: &scope,
                identity: &receipt.artifact,
                origin: &receipt.origin,
            };
            let approval = receipt.registered_approval();
            if planned(&receipt)
                && current_authorization(authority, request, approval.as_ref()).is_err()
            {
                return Ok(false);
            }
        }
        let mut owners = route_owners(snapshot, self.store.scope())?;
        for store in self.store.related()? {
            let gate = store.read_guard()?;
            let related = store.snapshot(gate.is_some())?;
            owners.extend(route_owners(&related, store.scope())?);
        }
        let mut contributions = plan
            .lock
            .artifacts()
            .iter()
            .flat_map(LockedArtifact::contributions);
        Ok(!contributions.any(|item| {
            item.key.kind == ContributionKind::Command
                && owners
                    .keys()
                    .any(|root| root.as_str() == item.key.name.as_str())
        }))
    }

    /// Carries update approval to unchanged approved nodes and independently
    /// retained, currently eligible roots. Changed dependency closures need fresh approval.
    ///
    /// # Errors
    /// Returns a typed failure if the original predecessor or its authority cannot be read.
    #[implements("FR-188-AC-5", "FR-060-AC-1")]
    pub fn approval_for_update_retry(
        &self,
        plan: &InstallPlan,
        approved: &InstallApproval,
    ) -> Result<Option<InstallApproval>> {
        let earlier = &approved.0;
        if plan.scope != earlier.scope
            || plan.scope.scope != *self.store.scope()
            || !plan.activate
            || !earlier.activate
            || plan.origin != ArtifactOrigin::Catalog
            || earlier.origin != ArtifactOrigin::Catalog
            || plan.lock.platform() != earlier.lock.platform()
            || !plan
                .lock
                .roots()
                .iter()
                .all(|root| earlier.lock.roots().contains(root))
        {
            return Ok(None);
        }
        let retained: Vec<_> = plan
            .lock
            .artifacts()
            .iter()
            .filter(|node| {
                !earlier.lock.artifacts().contains(node)
                    || plan.registered_approval(node.identity())
                        != earlier.registered_approval(node.identity())
            })
            .collect();
        if retained.is_empty() {
            return Ok(Some(InstallApproval(plan.clone())));
        }

        let authority = self.authority.read()?;
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        stale(snapshot.id, &plan.scope)?;
        for node in retained {
            let module = &node.identity().module;
            // An unapproved change can only be the exact retention of a
            // standalone active module, never a different dependency.
            if !node.dependencies().is_empty()
                || !plan.lock.roots().contains(module)
                || plan
                    .lock
                    .artifacts()
                    .iter()
                    .any(|other| other.dependencies().contains(module))
            {
                return Ok(None);
            }
            let Some(active) = snapshot
                .active
                .iter()
                .find(|active| &active.module == module)
            else {
                return Ok(None);
            };
            let receipt = snapshot.receipt(active.receipt).ok_or_else(invalid)?;
            let provenance = receipt.registered_approval();
            if locked_node(receipt, self.store.scope())? != *node
                || !receipt.dependencies.is_empty()
                || provenance != plan.registered_approval(node.identity())
                || self
                    .check_activation(&snapshot, active, authority.as_ref())
                    .is_err()
            {
                return Ok(None);
            }
        }
        Ok(Some(InstallApproval(plan.clone())))
    }

    fn plan_against(
        &self,
        lock: ResolutionLock,
        activate: bool,
        link: Option<&LinkCandidate>,
        baseline: Option<&ScopePlan>,
    ) -> Result<InstallPlan> {
        if lock.scope() != *self.store.scope() {
            return Err(approval_required());
        }
        let origin = match link {
            Some(link) => {
                if link.scope != *self.store.scope()
                    || link_node(&lock)?.identity().digest != *link.digest()
                {
                    return Err(mismatch());
                }
                ArtifactOrigin::Link {
                    directory: link.directory.clone(),
                }
            }
            None => ArtifactOrigin::Catalog,
        };
        let scope = self.scope_plan()?;
        if baseline.is_some_and(|expected| expected != &scope) {
            return Err(scope_changed());
        }
        let mut plan = InstallPlan {
            origins: BTreeMap::new(),
            assignments: self.selected_assignments(&lock)?,
            registrations: BTreeMap::new(),
            reviews: BTreeMap::new(),
            scope,
            lock,
            activate,
            origin,
            bundled: false,
        };
        plan.origins = plan
            .requests()
            .map(|request| {
                (
                    request.identity.module.clone(),
                    self.artifacts.module_origin(request),
                )
            })
            .collect();
        plan.registrations = plan
            .requests()
            .filter_map(|request| {
                self.artifacts
                    .registration(request)
                    .map(|binding| (request.identity.module.clone(), binding))
            })
            .collect();
        plan.reviews = plan
            .requests()
            .filter_map(|request| {
                self.artifacts
                    .review(request)
                    .map(|review| (request.identity.module.clone(), review))
            })
            .collect();
        let bundled = plan
            .requests()
            .all(|request| self.artifacts.is_bundled(request));
        plan.bundled = bundled;
        for request in plan.requests() {
            self.check_release(&plan, request)?;
        }
        Ok(plan)
    }

    #[implements("FR-200-AC-4", "FR-200-AC-7", "FR-201-AC-3")]
    fn selected_assignments(&self, lock: &ResolutionLock) -> Result<Vec<crate::RootAssignment>> {
        let assignments = self.artifacts.assignments()?;
        let mut selected = Vec::new();
        for node in lock.artifacts() {
            for command in node
                .contributions()
                .iter()
                .filter(|entry| entry.key.kind == ContributionKind::Command)
            {
                if let Some((source, assignment)) = assignments
                    .iter()
                    .find(|(_, a)| a.root.as_str() == command.key.name.as_str())
                {
                    if source != &node.identity().source
                        || assignment.module != node.identity().module
                    {
                        return Err(LifecycleError::new(
                            LifecycleCode::AdmissionRejected,
                            "The command root is reserved.",
                        )
                        .with_cause(LifecycleCause::Manifest(ManifestErrorCode::ReservedRoute)));
                    }
                    selected.push(assignment.clone());
                }
            }
        }
        Ok(selected)
    }

    #[implements("FR-203-AC-1", "FR-203-AC-3", "FR-203-AC-6")]
    fn check_release(&self, plan: &InstallPlan, request: ArtifactRequest<'_>) -> Result<()> {
        let binding = plan.registration(&request.identity.module);
        reject_withdrawn(self.store.scope(), binding, request.identity)
    }

    #[implements("FR-202-AC-1", "FR-203-AC-6", "FR-203-AC-8")]
    fn validate_approval(&self, plan: &InstallPlan) -> Result<()> {
        if self.selected_assignments(&plan.lock)? != plan.assignments {
            return Err(approval_required());
        }
        for request in plan.requests() {
            if matches!(request.origin, ArtifactOrigin::Catalog) {
                let registration = self
                    .artifacts
                    .registration(request)
                    .ok_or_else(super::artifact::metadata_missing)?;
                if plan.party(request.identity) != self.artifacts.module_origin(request)
                    || plan.registration(&request.identity.module) != Some(&registration)
                    || self.artifacts.review(request).as_ref()
                        != plan.review(&request.identity.module)
                {
                    return Err(approval_required());
                }
            }
        }
        plan.check_provenance()
    }

    /// Verifies and installs a host-approved exact plan.
    ///
    /// # Errors
    /// Returns the failing lifecycle condition and prior durable phase when known.
    #[implements(
        "FR-060-AC-1",
        "FR-062-AC-1",
        "FR-062-AC-2",
        "FR-062-AC-4",
        "FR-115-AC-3"
    )]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "installation consumes the captured stage and releases its ownership"
    )]
    pub fn install(
        &self,
        plan: &InstallPlan,
        approval: &InstallApproval,
        link: Option<LinkCandidate>,
        access: ArtifactAccess,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        let _publication = super::switch::for_admission::<A>(self.store.scope().state_root())?;
        if !super::invariants::approved(&approval.0, plan, &plan.scope.scope, self.store.scope()) {
            return Err(approval_required());
        }
        self.validate_approval(plan)?;
        let adapter = self.require_admission()?;
        let link_binding = match (&plan.origin, link.as_ref()) {
            (ArtifactOrigin::Catalog, None) => None,
            (ArtifactOrigin::Link { directory }, Some(candidate))
                if &candidate.directory == directory && candidate.scope == *self.store.scope() =>
            {
                let node = link_node(&plan.lock)?;
                if node.identity().digest != *candidate.digest() {
                    return Err(mismatch());
                }
                Some(&node.identity().module)
            }
            _ => return Err(approval_required()),
        };
        {
            let trust = self.authority.read()?;
            let gate = self.store.read_guard()?;
            let observed = self.snapshot(gate.is_some())?;
            stale(observed.id, &plan.scope)?;
            if let Some(result) =
                self.install_retry(plan, &observed, link_binding, trust.as_ref())?
            {
                return Ok(result);
            }
        }
        for request in plan.requests() {
            control.record(events::module(
                request.identity,
                None,
                ModulePhase::Unseen,
                ModulePhase::Discovered,
            ));
        }
        let prepared = self.prepare(plan, link.as_ref(), link_binding, access, adapter, control)?;
        self.validate_approval(plan)?;
        for request in plan.requests() {
            self.check_release(plan, request)?;
        }
        cancellation(control)?;
        let trust = self.authority.read()?;
        self.store.initialize(control)?;
        let _root = self.store.root_guard()?;
        let _writer = self.store.writer()?;
        let mut snapshot = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(snapshot.id, &plan.scope)?;
        for item in &prepared {
            current_authorization(
                trust.as_ref(),
                self.request(item.node.identity(), item.origin),
                item.approval.as_ref(),
            )?;
        }
        cancellation(control)?;
        self.store.enroll(control)?;
        let installation = self.install_receipts(
            &mut snapshot,
            &prepared,
            &plan.lock,
            trust.as_ref(),
            control,
        )?;
        if !plan.activate {
            return Ok(installation.publication);
        }
        control
            .checkpoint(FailurePoint::Installed)
            .map_err(|_| storage().after(installation.publication.clone()))?;
        let activation = self
            .activate(snapshot, &installation.ids, trust.as_ref(), false, control)
            .map_err(|error| error.after(installation.publication))?;
        let _ = control.checkpoint(FailurePoint::Activated);
        Ok(activation)
    }

    #[implements("FR-117-AC-3")]
    fn require_admission(&self) -> Result<&A> {
        self.admission.ok_or_else(|| {
            LifecycleError::new(
                LifecycleCode::AdmissionUnavailable,
                "Canonical module admission is unavailable.",
            )
        })
    }

    fn request<'b>(
        &'b self,
        identity: &'b ArtifactIdentity,
        origin: &'b ArtifactOrigin,
    ) -> ArtifactRequest<'b> {
        ArtifactRequest {
            scope: self.store.scope(),
            identity,
            origin,
        }
    }

    fn snapshot(&self, gate: bool) -> Result<Snapshot> {
        let snapshot = self.store.snapshot(gate)?;
        validate_snapshot(&snapshot, self.store.scope())?;
        for receipt in &snapshot.receipts {
            Self::stored_manifest(receipt)?;
        }
        Ok(snapshot)
    }

    fn stored_manifest(receipt: &Receipt) -> Result<A::Manifest> {
        serde_json::from_str(receipt.manifest.get()).map_err(|_| invalid())
    }

    fn install_retry(
        &self,
        plan: &InstallPlan,
        snapshot: &Snapshot,
        link: Option<&ModuleId>,
        trust: &dyn AuthorityRead,
    ) -> Result<Option<Publication>> {
        if !plan.activate {
            return Ok(None);
        }
        let mut selected = Vec::new();
        for node in plan.lock.artifacts() {
            let origin = if link == Some(&node.identity().module) {
                &plan.origin
            } else {
                &ArtifactOrigin::Catalog
            };
            let Some(activation) = snapshot
                .active
                .iter()
                .find(|item| item.module == node.identity().module)
            else {
                return Ok(None);
            };
            let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
            let bound_lock =
                ResolutionLock::decode(receipt.lock.get().as_bytes(), self.store.scope())
                    .map_err(|_| invalid())?;
            let bound_node = bound_lock
                .artifacts()
                .iter()
                .find(|item| item.identity() == &receipt.artifact)
                .ok_or_else(invalid)?;
            if receipt.party != plan.party(node.identity())
                || receipt.assignments != assignments_for(plan, &node.identity().module)
                || receipt.artifact != *node.identity()
                || receipt.review.as_ref() != plan.review(&node.identity().module)
                || receipt.registration.as_ref() != plan.registration(&node.identity().module)
                || receipt.origin != *origin
                || bound_node != node
                || self.check_activation(snapshot, activation, trust).is_err()
            {
                return Ok(None);
            }
            selected.push(receipt.id);
        }
        Ok(Some(Publication {
            generation: snapshot.id,
            phase: CommitPhase::Unchanged,
            receipts: selected,
        }))
    }

    #[implements(
        "FR-061-AC-2",
        "FR-061-AC-5",
        "FR-117-AC-2",
        "FR-117-AC-4",
        "FR-117-AC-6"
    )]
    fn prepare<'b>(
        &self,
        plan: &'b InstallPlan,
        link: Option<&'b LinkCandidate>,
        link_module: Option<&ModuleId>,
        access: ArtifactAccess,
        admission: &A,
        control: &dyn LifecycleControl,
    ) -> Result<Vec<Prepared<'b, A::Manifest>>> {
        let mut prepared = Vec::new();
        for node in plan.lock.artifacts() {
            cancellation(control)?;
            let link = link.filter(|_| link_module == Some(&node.identity().module));
            let origin = if link.is_some() {
                &plan.origin
            } else {
                &ArtifactOrigin::Catalog
            };
            let request = self.request(node.identity(), origin);
            let approval = plan.registered_approval(node.identity());
            current_authorization(self.authority.read()?.as_ref(), request, approval.as_ref())?;
            let (stage, manifest) =
                self.candidate(plan, node, request, link, access, admission, control)?;
            prepared.push(Prepared {
                approval,
                node,
                stage,
                origin,
                manifest,
            });
        }
        Ok(prepared)
    }

    /// Stages one artifact and checks it against its release, its digest and the lock.
    #[implements(
        "FR-060-AC-13",
        "FR-061-AC-2",
        "FR-061-AC-5",
        "FR-117-AC-2",
        "FR-117-AC-4",
        "FR-117-AC-6"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "installation and approval in advance check one node of a plan alike"
    )]
    fn candidate<'b>(
        &self,
        plan: &InstallPlan,
        node: &LockedArtifact,
        request: ArtifactRequest<'_>,
        link: Option<&'b LinkCandidate>,
        access: ArtifactAccess,
        admission: &A,
        control: &dyn LifecycleControl,
    ) -> Result<(Sealed<'b>, A::Manifest)> {
        let stage = if let Some(link) = link {
            Sealed::Link(&link.stage)
        } else {
            let release = self.artifacts.release(request, access)?;
            if self.artifacts.review(request).as_ref() != plan.review(&node.identity().module) {
                return Err(approval_required());
            }
            validate_release(&plan.lock, node, &release)?;
            if let Some(retained) =
                self.retained_candidate(request, plan.registration(&node.identity().module))?
            {
                retained
            } else {
                let bytes = self.artifacts.open(request, access)?;
                control.record(ModuleLifecycleEvent::Download(node.identity().clone()));
                Sealed::Package(Stage::package(
                    &self.store.stage_directory()?,
                    bytes,
                    &node.identity().digest,
                    self.limits,
                )?)
            }
        };
        control
            .checkpoint(FailurePoint::Staged)
            .map_err(|_| storage())?;
        let mut admitted = admission
            .admit(
                AdmissionContext {
                    party: plan.party(node.identity()),
                    scope: self.store.scope(),
                    reserved_roots: self.reservations,
                },
                node.identity(),
                &stage.content(),
            )
            .map_err(|error| error.with_module(&node.identity().module))?;
        if !canonicalize_contributions(&mut admitted.contributions)
            || admitted.contributions != node.contributions()
        {
            return Err(admission_mismatch());
        }
        control.record(events::module(
            node.identity(),
            None,
            ModulePhase::Discovered,
            ModulePhase::Verified,
        ));
        Ok((stage, admitted.manifest))
    }

    fn retained_candidate(
        &self,
        request: ArtifactRequest<'_>,
        registration: Option<&[u8; 32]>,
    ) -> Result<Option<Sealed<'static>>> {
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let Some(receipt) = snapshot.receipts.iter().find(|receipt| {
            receipt.artifact == *request.identity
                && receipt.origin == *request.origin
                && receipt.registration.as_ref() == registration
        }) else {
            return Ok(None);
        };
        let (guard, path) = match self.store.pin(&receipt.seal, self.limits) {
            Ok(pinned) => pinned,
            Err(error) if error.code() == LifecycleCode::ArtifactMismatch => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(Sealed::Retained {
            pin: ArtifactPin {
                _guard: guard,
                path,
            },
            seal: receipt.seal.clone(),
        }))
    }

    fn install_receipts(
        &self,
        snapshot: &mut Snapshot,
        prepared: &[Prepared<'_, A::Manifest>],
        lock: &ResolutionLock,
        trust: &dyn AuthorityRead,
        control: &dyn LifecycleControl,
    ) -> Result<Installation> {
        let predecessor = snapshot.id;
        snapshot.upgrade();
        let lock_json = serde_json::to_string(lock).map_err(|_| invalid())?;
        let lock = RawValue::from_string(lock_json).map_err(|_| invalid())?;
        let mut selected = BTreeMap::new();
        let mut remaining: Vec<_> = prepared.iter().collect();
        while !remaining.is_empty() {
            let count = remaining.len();
            let mut later = Vec::new();
            for item in remaining {
                if let Some(dependencies) = item
                    .node
                    .dependencies()
                    .iter()
                    .map(|module| selected.get(module).map(|id| (module.clone(), *id)))
                    .collect::<Option<Vec<_>>>()
                {
                    if let Some(stage) = item.stage.private_stage() {
                        self.store.promote(stage, self.limits, control)?;
                    } else {
                        self.store.verify(item.stage.seal(), self.limits)?;
                        self.store.confirm_content(item.stage.seal(), control)?;
                    }
                    let id = self.select_receipt(
                        snapshot,
                        predecessor,
                        item,
                        dependencies,
                        &lock,
                        trust,
                    )?;
                    selected.insert(item.node.identity().module.clone(), id);
                } else {
                    later.push(item);
                }
            }
            if later.len() == count {
                return Err(invalid());
            }
            remaining = later;
        }
        let ids: Vec<_> = selected.into_values().collect();
        let phase = if snapshot.id == predecessor {
            CommitPhase::Unchanged
        } else {
            CommitPhase::Installed
        };
        let publication = Publication {
            generation: snapshot.id,
            phase,
            receipts: ids.clone(),
        };
        let publication = if phase == CommitPhase::Installed {
            let result =
                self.store
                    .commit(predecessor, snapshot, publication, Some(trust), control);
            if result.is_ok()
                || result
                    .as_ref()
                    .is_err_and(|error| error.code() == LifecycleCode::RetirementUnconfirmed)
            {
                for receipt in snapshot
                    .receipts
                    .iter()
                    .filter(|receipt| receipt.id.generation == snapshot.id)
                {
                    control.record(events::module(
                        &receipt.artifact,
                        Some(receipt.id),
                        ModulePhase::Verified,
                        ModulePhase::Installed,
                    ));
                }
            }
            result?
        } else {
            publication
        };
        Ok(Installation { ids, publication })
    }

    #[implements("FR-202-AC-1", "FR-200-AC-7", "FR-201-AC-3")]
    fn select_receipt(
        &self,
        snapshot: &mut Snapshot,
        predecessor: GenerationId,
        item: &Prepared<'_, A::Manifest>,
        dependencies: Vec<(ModuleId, ReceiptId)>,
        lock: &RawValue,
        trust: &dyn AuthorityRead,
    ) -> Result<ReceiptId> {
        let (registration, party, review, assignments) = match &item.approval {
            Some(approval) => (
                Some(approval.registration),
                approval.party,
                approval.review.as_ref(),
                approval.assignments.as_slice(),
            ),
            None => (None, crate::ModuleOrigin::Linked, None, &[][..]),
        };
        if matches!(item.origin, ArtifactOrigin::Catalog) && registration.is_none() {
            return Err(super::artifact::metadata_missing());
        }
        if let Some(receipt) = snapshot.receipts.iter().find(|receipt| {
            receipt.artifact == *item.node.identity()
                && receipt.party == party
                && receipt.assignments == assignments
                && receipt.review.as_ref() == review
                && receipt.registration == registration
                && receipt.origin == *item.origin
                && receipt.dependencies == dependencies
                && &receipt.seal == item.stage.seal()
                && serde_json::from_str::<A::Manifest>(receipt.manifest.get())
                    .is_ok_and(|manifest| manifest == item.manifest)
        }) {
            return Ok(receipt.id);
        }
        if snapshot.id == predecessor {
            snapshot.id = self.store.allocate(snapshot.id)?;
        }
        let verification = current_authorization(
            trust,
            self.request(item.node.identity(), item.origin),
            item.approval.as_ref(),
        )?;
        let id = ReceiptId {
            scope: scope_key(self.store.scope())?,
            generation: snapshot.id,
            index: index(snapshot.receipts.len())?,
        };
        snapshot.receipts.push(Receipt {
            enriched: registration.is_some(),
            party,
            assignments: assignments.to_vec(),
            review: review.cloned(),
            registration,
            id,
            artifact: item.node.identity().clone(),
            origin: item.origin.clone(),
            verification,
            seal: item.stage.seal().clone(),
            manifest: serde_json::value::to_raw_value(&item.manifest).map_err(|_| invalid())?,
            lock: lock.to_owned(),
            dependencies,
        });
        Ok(id)
    }

    fn activate(
        &self,
        mut snapshot: Snapshot,
        ids: &[ReceiptId],
        authority: &dyn AuthorityRead,
        force: bool,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        let predecessor = snapshot.id;
        snapshot.upgrade();
        let mut modules = BTreeSet::new();
        let mut proposed = Vec::new();
        for id in ids {
            let receipt = snapshot.receipt(*id).ok_or_else(receipt_missing)?;
            if !modules.insert(receipt.artifact.module.clone()) {
                return Err(activation_rejected(LifecycleCause::ModuleConflict));
            }
            let trust: Vec<_> = self
                .closure_trust(&snapshot, &receipt_closure(&snapshot, *id)?, authority)?
                .into_iter()
                .collect();
            if !force
                && snapshot
                    .active
                    .iter()
                    .any(|active| active.receipt == *id && active.trust == trust)
            {
                continue;
            }
            proposed.push(Activation {
                module: receipt.artifact.module.clone(),
                receipt: *id,
                id: ActivationId {
                    scope: scope_key(self.store.scope())?,
                    generation: GenerationId(0),
                    index: index(proposed.len())?,
                },
                trust,
            });
        }
        if proposed.is_empty() {
            self.check_selected_trust(&snapshot, ids, authority)?;
            return Ok(Publication {
                generation: predecessor,
                phase: CommitPhase::Unchanged,
                receipts: ids.to_owned(),
            });
        }
        cancellation(control)?;
        let id = self.store.allocate(predecessor)?;
        let mut changes = Vec::new();
        for mut activation in proposed {
            let displaced = snapshot
                .active
                .iter()
                .find(|item| item.module == activation.module)
                .map(|item| item.receipt);
            if displaced != Some(activation.receipt) {
                if let Some(old) = displaced {
                    let receipt = snapshot.receipt(old).ok_or_else(invalid)?;
                    changes.push(events::module(
                        &receipt.artifact,
                        Some(old),
                        ModulePhase::Active,
                        ModulePhase::Superseded,
                    ));
                }
                let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
                changes.push(events::module(
                    &receipt.artifact,
                    Some(receipt.id),
                    events::previous(&snapshot, receipt.id),
                    ModulePhase::Active,
                ));
            }
            activation.id.generation = id;
            snapshot.select(activation);
        }
        snapshot
            .active
            .sort_unstable_by(|left, right| left.module.cmp(&right.module));
        snapshot.id = id;
        if !dependencies_active(&snapshot)? {
            return Err(activation_rejected(LifecycleCause::DependencyInactive));
        }
        validate_active(&snapshot, scope_key(self.store.scope())?)?;
        self.check_selected_trust(&snapshot, ids, authority)?;
        self.check_registries(&snapshot)?;
        let result = self.store.commit(
            predecessor,
            &snapshot,
            Publication {
                generation: id,
                phase: CommitPhase::Active,
                receipts: ids.to_owned(),
            },
            Some(authority),
            control,
        );
        events::committed(control, &result, changes);
        result
    }

    #[implements("FR-062-AC-8", "FR-062-AC-11", "FR-200-AC-6")]
    fn check_registries(&self, snapshot: &Snapshot) -> Result<()> {
        let own = route_owners(snapshot, self.store.scope())?;
        if own
            .iter()
            .any(|(root, _)| self.reservations.contains(root.as_str()))
        {
            return Err(activation_rejected(LifecycleCause::ReservedRoute));
        }
        for store in self.store.related()? {
            let gate = store.read_guard()?;
            let related: Snapshot = store.snapshot(gate.is_some())?;
            validate_snapshot(&related, store.scope())?;
            if let Some((_, owner)) = route_owners(&related, store.scope())?
                .into_iter()
                .find(|(root, _)| own.contains_key(root))
            {
                return Err(activation_rejected(LifecycleCause::RouteConflict).with_module(&owner));
            }
        }
        Ok(())
    }

    /// Revalidates and explicitly activates selected retained receipts.
    ///
    /// # Errors
    /// Returns the first failed whole-selection guard in rollback order.
    #[implements("FR-062-AC-4", "FR-062-AC-5", "FR-062-AC-9")]
    pub fn rollback(
        &self,
        plan: &ReceiptPlan,
        approval: &ReceiptApproval,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        let _publication = super::switch::for_admission::<A>(self.store.scope().state_root())?;
        let ids = self.selected(plan, approval, ReceiptAction::Rollback)?;
        let adapter = self.require_admission()?;
        let trust = self.authority.read()?;
        self.store.initialize(control)?;
        let _root = self.store.root_guard()?;
        let _writer = self.store.writer()?;
        let snapshot = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(snapshot.id, &plan.scope)?;
        let mut closure = BTreeSet::new();
        for id in ids {
            closure.extend(receipt_closure(&snapshot, *id)?);
        }
        let current = self.closure_trust(&snapshot, &closure, trust.as_ref())?;
        for id in &closure {
            let receipt = snapshot.receipt(*id).ok_or_else(receipt_missing)?;
            reject_withdrawn(
                self.store.scope(),
                receipt.registration.as_ref(),
                &receipt.artifact,
            )?;
        }
        if snapshot.active.iter().any(|active| {
            closure.contains(&active.receipt)
                && !ids.contains(&active.receipt)
                && !trust_is_current(active, &current)
        }) {
            return Err(superseded_trust());
        }
        let verified: Vec<_> = closure
            .iter()
            .map(|id| {
                let receipt = snapshot.receipt(*id).ok_or_else(receipt_missing)?;
                Ok((receipt, self.store.verify(&receipt.seal, self.limits)?))
            })
            .collect::<Result<_>>()?;
        let mut reserved = false;
        for (receipt, content) in verified {
            let admitted = adapter.admit(
                AdmissionContext {
                    party: receipt.party,
                    scope: self.store.scope(),
                    reserved_roots: self.reservations,
                },
                &receipt.artifact,
                &content,
            );
            let mut admitted = match admitted.map_err(retained_refusal) {
                Ok(admitted) => admitted,
                // Compatibility of the whole selection precedes a registry conflict.
                Err(error) if error.code() == LifecycleCode::ActivationRejected => {
                    reserved = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let lock = ResolutionLock::decode(receipt.lock.get().as_bytes(), self.store.scope())
                .map_err(|_| invalid())?;
            let node = lock
                .artifacts()
                .iter()
                .find(|node| node.identity() == &receipt.artifact)
                .ok_or_else(invalid)?;
            if admitted.manifest != Self::stored_manifest(receipt)?
                || !canonicalize_contributions(&mut admitted.contributions)
                || admitted.contributions != node.contributions()
            {
                return Err(admission_mismatch());
            }
        }
        if reserved {
            return Err(activation_rejected(LifecycleCause::ReservedRoute));
        }
        self.activate(snapshot, ids, trust.as_ref(), true, control)
    }

    /// Removes exact receipts and their activations from one scope.
    ///
    /// # Errors
    /// Returns a stale plan, dependency-in-use or state failure.
    #[implements("FR-062-AC-6", "FR-115-AC-4")]
    pub fn uninstall(
        &self,
        plan: &ReceiptPlan,
        approval: &ReceiptApproval,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        let _publication = super::switch::for_admission::<A>(self.store.scope().state_root())?;
        let ids = self.selected(plan, approval, ReceiptAction::Uninstall)?;
        let visible = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(visible.id, &plan.scope)?;
        if !visible
            .receipts
            .iter()
            .any(|receipt| ids.contains(&receipt.id))
        {
            return Ok(Publication {
                generation: visible.id,
                phase: CommitPhase::Unchanged,
                receipts: Vec::new(),
            });
        }
        self.store.initialize(control)?;
        let _root = self.store.root_guard()?;
        let _writer = self.store.writer()?;
        let mut snapshot = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(snapshot.id, &plan.scope)?;
        if snapshot.receipts.iter().any(|receipt| {
            !ids.contains(&receipt.id)
                && receipt
                    .dependencies
                    .iter()
                    .any(|(_, dependency)| ids.contains(dependency))
        }) {
            return Err(LifecycleError::new(
                LifecycleCode::DependencyInUse,
                "A retained receipt depends on the selected receipt.",
            ));
        }
        let predecessor = snapshot.id;
        let changes = snapshot
            .receipts
            .iter()
            .filter(|receipt| ids.contains(&receipt.id))
            .map(|receipt| {
                events::module(
                    &receipt.artifact,
                    Some(receipt.id),
                    events::previous(&snapshot, receipt.id),
                    ModulePhase::Removed,
                )
            })
            .collect();
        let removed = snapshot
            .receipts
            .iter()
            .filter(|receipt| ids.contains(&receipt.id))
            .map(|receipt| receipt.id)
            .collect();
        snapshot.remove(ids);
        cancellation(control)?;
        snapshot.id = self.store.allocate(predecessor)?;
        let result = self.store.commit(
            predecessor,
            &snapshot,
            Publication {
                generation: snapshot.id,
                phase: CommitPhase::Removed,
                receipts: removed,
            },
            None,
            control,
        );
        events::committed(control, &result, changes);
        result
    }

    fn selected<'b>(
        &self,
        plan: &'b ReceiptPlan,
        approval: &ReceiptApproval,
        action: ReceiptAction,
    ) -> Result<&'b [ReceiptId]> {
        if !super::invariants::approved(
            &approval.0,
            plan,
            (&plan.scope.scope, plan.action),
            (self.store.scope(), action),
        ) {
            return Err(approval_required());
        }
        Ok(&plan.ids)
    }

    /// Repairs only the existing authoritative generation and pending publication.
    ///
    /// # Errors
    /// Returns a typed reference, retirement or storage failure.
    #[implements("FR-063-AC-8")]
    pub fn repair(&self, control: &dyn LifecycleControl) -> Result<Publication> {
        let _publication = super::switch::for_admission::<A>(self.store.scope().state_root())?;
        self.store.repair(control, |snapshot: &Snapshot| {
            validate_snapshot(snapshot, self.store.scope())
        })
    }

    /// Reclaims unreachable content and abandoned staging under publication guards.
    ///
    /// # Errors
    /// Refuses to reclaim shared content if any enrolled scope cannot be read safely.
    pub fn reclaim(&self) -> Result<()> {
        let _publication = super::switch::for_admission::<A>(self.store.scope().state_root())?;
        self.store.reclaim(validate_snapshot)
    }

    /// Lists retained receipts from one committed generation without repair or remote I/O.
    ///
    /// # Errors
    /// Returns a typed state or publication error when the scope cannot be read.
    #[implements("FR-119-AC-1", "FR-119-AC-2", "FR-119-AC-3")]
    #[implements("FR-202-AC-1", "FR-202-AC-3", "FR-202-AC-4")]
    #[implements("FR-208-AC-3", "FR-208-AC-4", "FR-208-AC-5")]
    pub fn list(&self) -> Result<Vec<ModuleListing>> {
        self.list_snapshot().map(|(_, rows)| rows)
    }

    /// Reads the update predecessor and all retained rows under one publication guard.
    ///
    /// The generation belongs to the entire snapshot. A retained receipt can
    /// predate it, including when rollback selected an earlier artifact again.
    ///
    /// # Errors
    /// Returns the same state and publication errors as [`Self::list`].
    #[implements("FR-062-AC-3")]
    pub fn list_snapshot(&self) -> Result<(ScopePlan, Vec<ModuleListing>)> {
        let authority = self.authority.read();
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let mut rows = Vec::new();
        for receipt in &snapshot.receipts {
            let activation = snapshot
                .active
                .iter()
                .find(|item| item.receipt == receipt.id);
            let evidence = if snapshot.binds_registrations() && receipt.enriched {
                authority
                    .as_ref()
                    .map_err(LifecycleError::code)
                    .and_then(|authority| {
                        self.receipt_authorization(&snapshot, receipt, authority.as_ref())
                            .map_err(|error| error.code())
                    })
                    .map(drop)
            } else {
                self.require_evidence(receipt).map_err(|error| error.code())
            };
            let ineligible = evidence.err().or_else(|| {
                activation.and_then(|activation| {
                    authority
                        .as_ref()
                        .map_err(LifecycleError::code)
                        .and_then(|authority| {
                            self.check_activation(&snapshot, activation, authority.as_ref())
                                .map_err(|error| error.code())
                        })
                        .err()
                })
            });
            let state = snapshot.state(receipt.id);
            let reason =
                (state == ReceiptState::Unknown).then_some(HistoryReason::HistoryUnrecorded);
            rows.push(ModuleListing {
                state,
                reason,
                assignments: if evidence.is_ok() {
                    receipt.assignments.clone()
                } else {
                    Vec::new()
                },
                publisher: receipt.artifact.module.publisher().to_owned(),
                party: if evidence.is_ok() {
                    receipt.party
                } else {
                    crate::ModuleOrigin::Community
                },
                review: if evidence.is_ok() {
                    receipt.review.clone()
                } else {
                    None
                },
                artifact: receipt.artifact.clone(),
                receipt: receipt.id,
                activation: activation.map(|item| item.id),
                ineligible,
                dependencies: receipt
                    .dependencies
                    .iter()
                    .map(|(module, _)| module.clone())
                    .collect(),
            });
        }
        rows.sort_unstable_by(|left, right| {
            (&left.artifact.module, left.receipt).cmp(&(&right.artifact.module, right.receipt))
        });
        let baseline = ScopePlan {
            scope: self.store.scope().clone(),
            generation: snapshot.id,
        };
        Ok((baseline, rows))
    }

    /// Composes currently eligible static bindings from the selected scope.
    ///
    /// # Errors
    /// Returns a typed state or publication error when the scope cannot be read.
    #[implements("FR-064-AC-3")]
    pub fn bindings(&self) -> Result<Vec<ContributionBinding>> {
        self.require_admission()?;
        let authority = self.authority.read()?;
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let mut bindings = Vec::new();
        for activation in &snapshot.active {
            if self
                .check_activation(&snapshot, activation, authority.as_ref())
                .is_err()
            {
                continue;
            }
            let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
            let lock = ResolutionLock::decode(receipt.lock.get().as_bytes(), self.store.scope())
                .map_err(|_| invalid())?;
            let node = lock
                .artifacts()
                .iter()
                .find(|item| item.identity() == &receipt.artifact)
                .ok_or_else(invalid)?;
            bindings.extend(
                node.contributions()
                    .iter()
                    .map(|declaration| ContributionBinding {
                        scope: self.store.scope().clone(),
                        module: activation.module.clone(),
                        receipt: receipt.id,
                        activation: activation.id,
                        contribution: declaration.key.clone(),
                    }),
            );
        }
        Ok(bindings)
    }

    /// Returns every active module, including those that cannot be used now.
    ///
    /// # Errors
    /// Returns a typed state, authority or publication error when the scope cannot be read.
    #[implements("FR-131-AC-3", "FR-131-AC-4")]
    pub(super) fn active_modules(&self) -> Result<Vec<ActiveModule>> {
        let authority = self.authority.read()?;
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        snapshot
            .active
            .iter()
            .map(|activation| {
                let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
                Ok(ActiveModule {
                    party: receipt.party,
                    assignments: receipt.assignments.clone(),
                    artifact: receipt.artifact.clone(),
                    receipt: receipt.id,
                    activation: activation.id,
                    contributions: locked_node(receipt, self.store.scope())?
                        .contributions()
                        .iter()
                        .map(|item| item.key.clone())
                        .collect(),
                    content: self
                        .check_activation(&snapshot, activation, authority.as_ref())
                        .and_then(|()| self.store.verify(&receipt.seal, self.limits)),
                })
            })
            .collect()
    }

    /// Returns the admitted declarations of one retained receipt.
    ///
    /// # Errors
    /// Returns `receipt_missing` for an absent receipt, or a typed state failure.
    pub fn manifest(&self, receipt: ReceiptId) -> Result<A::Manifest> {
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        Self::stored_manifest(snapshot.receipt(receipt).ok_or_else(receipt_missing)?)
    }

    /// Selects an exact contribution from the current scope's static registry.
    ///
    /// # Errors
    /// Reports an installed inactive contribution, absent receipt or current authority failure.
    #[implements("FR-064-AC-1")]
    pub fn select(
        &self,
        module: &ModuleId,
        contribution: &ContributionKey,
    ) -> Result<ContributionBinding> {
        self.require_admission()?;
        let authority = self.authority.read()?;
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let mut installed = false;
        for receipt in snapshot
            .receipts
            .iter()
            .filter(|receipt| receipt.artifact.module == *module)
        {
            if !declares(receipt, self.store.scope(), contribution)? {
                continue;
            }
            installed = true;
            if let Some(activation) = snapshot
                .active
                .iter()
                .find(|activation| activation.receipt == receipt.id)
            {
                self.check_activation(&snapshot, activation, authority.as_ref())?;
                return Ok(ContributionBinding {
                    scope: self.store.scope().clone(),
                    module: module.clone(),
                    receipt: receipt.id,
                    activation: activation.id,
                    contribution: contribution.clone(),
                });
            }
        }
        if installed {
            Err(LifecycleError::new(
                LifecycleCode::ModuleInactive,
                "The installed contribution requires explicit activation.",
            ))
        } else {
            Err(receipt_missing())
        }
    }

    /// Resolves the contributions of a selected profile, bundle or server to exact bindings.
    ///
    /// A bundle includes the members of its profiles. Each contribution appears once, in
    /// the canonical order of its declaration. A member of another module is bound to the
    /// receipt that the dependency closure pins. A server is its own only member. Other
    /// contributions have no members.
    ///
    /// # Errors
    /// Denies a stale, inactive or untrusted selection, or returns a typed state failure.
    #[implements("FR-181-AC-2", "FR-181-AC-10")]
    pub fn members(&self, selection: &ContributionBinding) -> Result<Vec<MemberBinding>> {
        if selection.scope != *self.store.scope() {
            return Err(stale_binding());
        }
        self.require_admission()?;
        let authority = self.authority.read()?;
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let activation = current_activation(&snapshot, selection)?;
        self.check_activation(&snapshot, activation, authority.as_ref())?;
        let direct = declared_members(&snapshot, selection)?;
        let mut members = Vec::new();
        if selection.contribution.kind == ContributionKind::Server {
            add_member(&mut members, &snapshot, selection.clone(), None)?;
        }
        for binding in direct {
            if binding.contribution.kind == ContributionKind::Profile {
                for member in declared_members(&snapshot, &binding)? {
                    add_member(&mut members, &snapshot, member, Some(&binding))?;
                }
            } else {
                let profile =
                    (selection.contribution.kind == ContributionKind::Profile).then_some(selection);
                add_member(&mut members, &snapshot, binding, profile)?;
            }
        }
        Ok(members)
    }

    /// Acquires final authority for a selected executable or data contribution.
    ///
    /// # Errors
    /// Denies an inactive, stale, revoked or corrupted binding before start.
    #[implements("FR-064-AC-1", "FR-064-AC-2", "FR-064-AC-5")]
    pub fn authorize(&self, binding: &ContributionBinding) -> Result<ReceiptLease<'_>> {
        self.authorize_start(binding)
    }

    /// Acquires final authority for one operation on a selected command binding.
    ///
    /// # Errors
    /// Denies unapproved authority before credential lookup or provider dispatch.
    #[implements("FR-064-AC-4", "FR-064-AC-6")]
    pub fn authorize_broker(
        &self,
        binding: &ContributionBinding,
        command: &[String],
        operation: &Operation,
    ) -> Result<(ReceiptLease<'_>, OperationGrant)> {
        let lease = self.authorize_start(binding)?;
        if binding.contribution.kind != ContributionKind::Command {
            return Err(ungranted());
        }
        let grant = lease.authority.grant(binding, command, operation)?;
        Ok((lease, grant))
    }

    #[implements("FR-203-AC-2", "FR-203-AC-5", "FR-203-AC-8")]
    pub(super) fn withdrawal(
        &self,
        binding: &ContributionBinding,
    ) -> Result<Option<crate::Withdrawal>> {
        let gate = self.store.read_guard()?.ok_or_else(stale_binding)?;
        let snapshot = self.snapshot(true)?;
        let receipt = snapshot
            .receipt(binding.receipt)
            .ok_or_else(stale_binding)?;
        let result = crate::withdrawal::decision(
            self.store.scope().state_root(),
            receipt.registration.as_ref(),
            &receipt.artifact,
        )
        .map_err(|_| invalid());
        drop(gate);
        result
    }

    #[implements("FR-203-AC-2", "FR-203-AC-6", "FR-203-AC-8")]
    fn authorize_start(&self, binding: &ContributionBinding) -> Result<ReceiptLease<'_>> {
        if binding.scope != *self.store.scope() {
            return Err(stale_binding());
        }
        let _adapter = self.require_admission()?;
        let authority = self.authority.read()?;
        let gate = self.store.read_guard()?.ok_or_else(stale_binding)?;
        let snapshot = self.snapshot(true)?;
        let activation = current_activation(&snapshot, binding)?;
        self.check_activation(&snapshot, activation, authority.as_ref())?;
        let receipt = snapshot
            .receipt(binding.receipt)
            .ok_or_else(stale_binding)?;
        if !declares(receipt, self.store.scope(), &binding.contribution)? {
            return Err(stale_binding());
        }
        let (guard, path) = self.store.pin(&receipt.seal, self.limits)?;
        Ok(ReceiptLease {
            authority,
            store: &self.store,
            gate,
            pin: ArtifactPin {
                _guard: guard,
                path,
            },
        })
    }

    fn require_evidence(&self, receipt: &Receipt) -> Result<()> {
        receipt.require_evidence()?;
        if receipt.party != crate::ModuleOrigin::FirstParty {
            return Ok(());
        }
        if receipt.artifact.source.as_str() == crate::OFFICIAL_SOURCE_ID {
            // The built-in registration was already checked by require_evidence.
            return Ok(());
        }
        let request = self.request(&receipt.artifact, &receipt.origin);
        // Private grants need the exact approved endpoint and a matching
        // assignment. A mutable source ID or a retained party label proves neither.
        let denied = || {
            LifecycleError::new(
                LifecycleCode::TrustDenied,
                "The private source and command approval cannot be established.",
            )
        };
        if self.artifacts.registration(request) != receipt.registration
            || self.artifacts.module_origin(request) != crate::ModuleOrigin::FirstParty
        {
            return Err(denied());
        }
        let lock = ResolutionLock::decode(receipt.lock.get().as_bytes(), self.store.scope())
            .map_err(|_| invalid())?;
        let node = lock
            .artifacts()
            .iter()
            .find(|item| item.identity() == &receipt.artifact)
            .ok_or_else(invalid)?;
        let release = self
            .artifacts
            .release(request, ArtifactAccess::Offline)
            .map_err(|_| denied())?;
        validate_release(&lock, node, &release).map_err(|_| denied())?;
        let approvals = self.artifacts.assignments().map_err(|_| denied())?;
        if !receipt.assignments.iter().all(|item| {
            approvals.iter().any(|(source, assignment)| {
                source == &receipt.artifact.source && assignment == item
            })
        }) {
            return Err(denied());
        }
        Ok(())
    }

    fn receipt_authorization(
        &self,
        snapshot: &Snapshot,
        receipt: &Receipt,
        authority: &dyn AuthorityRead,
    ) -> Result<TrustId> {
        let request = self.request(&receipt.artifact, &receipt.origin);
        if snapshot.binds_registrations() && matches!(request.origin, ArtifactOrigin::Catalog) {
            receipt.require_evidence()?;
            let approval = receipt.registered_approval().ok_or_else(invalid)?;
            return authority.registered_authorization(request, &approval);
        }
        self.require_evidence(receipt)?;
        authority.authorization(request)
    }

    /// Reads the current authorization of every receipt in a dependency closure.
    fn closure_trust(
        &self,
        snapshot: &Snapshot,
        closure: &BTreeSet<ReceiptId>,
        authority: &dyn AuthorityRead,
    ) -> Result<BTreeMap<ReceiptId, TrustId>> {
        closure
            .iter()
            .map(|id| {
                let receipt = snapshot.receipt(*id).ok_or_else(invalid)?;
                if let Some(record) = crate::withdrawal::decision(
                    self.store.scope().state_root(),
                    receipt.registration.as_ref(),
                    &receipt.artifact,
                )
                .map_err(|_| invalid())?
                    && record.status == crate::WithdrawalStatus::Blocked
                {
                    return Err(LifecycleError::withdrawn(&record));
                }
                Ok((
                    *id,
                    self.receipt_authorization(snapshot, receipt, authority)?,
                ))
            })
            .collect()
    }

    fn check_activation(
        &self,
        snapshot: &Snapshot,
        activation: &Activation,
        authority: &dyn AuthorityRead,
    ) -> Result<()> {
        self.check_selected_trust(snapshot, &[activation.receipt], authority)?;
        for (id, _) in &activation.trust {
            let receipt = snapshot.receipt(*id).ok_or_else(invalid)?;
            let content = self.store.verify(&receipt.seal, self.limits)?;
            if let Some(adapter) = self.admission {
                let mut admitted = adapter.admit(
                    AdmissionContext {
                        party: receipt.party,
                        scope: self.store.scope(),
                        reserved_roots: self.reservations,
                    },
                    &receipt.artifact,
                    &content,
                )?;
                if admitted.manifest != Self::stored_manifest(receipt)?
                    || !canonicalize_contributions(&mut admitted.contributions)
                    || admitted.contributions
                        != locked_node(receipt, self.store.scope())?.contributions()
                {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }

    #[implements("FR-064-AC-7")]
    fn check_selected_trust(
        &self,
        snapshot: &Snapshot,
        ids: &[ReceiptId],
        authority: &dyn AuthorityRead,
    ) -> Result<()> {
        let mut required = BTreeSet::new();
        for id in ids {
            required.extend(receipt_closure(snapshot, *id)?);
        }
        let current = self.closure_trust(snapshot, &required, authority)?;
        for id in required {
            let selected = snapshot
                .active
                .iter()
                .find(|activation| activation.receipt == id)
                .ok_or_else(|| activation_rejected(LifecycleCause::DependencyInactive))?;
            if !trust_is_current(selected, &current) {
                return Err(superseded_trust());
            }
        }
        Ok(())
    }
}

/// One contribution reached from a selected profile, bundle or server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemberBinding {
    /// Exact current binding of the contribution.
    pub binding: ContributionBinding,
    /// Artifact that declares the contribution.
    pub artifact: ArtifactIdentity,
    /// Profiles that name the contribution, each with its own exact binding.
    pub profiles: Vec<ContributionBinding>,
}

/// One active receipt and whether its content is currently eligible.
pub(super) struct ActiveModule {
    pub(super) party: crate::ModuleOrigin,
    pub(super) assignments: Vec<crate::RootAssignment>,
    pub(super) artifact: ArtifactIdentity,
    pub(super) receipt: ReceiptId,
    pub(super) activation: ActivationId,
    pub(super) contributions: Vec<ContributionKey>,
    /// Verified content directory, or the reason that denies use.
    pub(super) content: Result<PathBuf>,
}

pub(super) fn locked_node(receipt: &Receipt, scope: &InstallScope) -> Result<LockedArtifact> {
    ResolutionLock::decode(receipt.lock.get().as_bytes(), scope)
        .map_err(|_| invalid())?
        .artifacts()
        .iter()
        .find(|node| node.identity() == &receipt.artifact)
        .cloned()
        .ok_or_else(invalid)
}

fn current_activation<'s>(
    snapshot: &'s Snapshot,
    binding: &ContributionBinding,
) -> Result<&'s Activation> {
    snapshot
        .active
        .iter()
        .find(|activation| {
            activation.module == binding.module
                && activation.receipt == binding.receipt
                && activation.id == binding.activation
        })
        .ok_or_else(stale_binding)
}

/// Binds the direct members of a contribution through its receipt's pinned closure.
fn declared_members(
    snapshot: &Snapshot,
    owner: &ContributionBinding,
) -> Result<Vec<ContributionBinding>> {
    let receipt = snapshot.receipt(owner.receipt).ok_or_else(invalid)?;
    let node = locked_node(receipt, &owner.scope)?;
    let declaration = node
        .contributions()
        .iter()
        .find(|item| item.key == owner.contribution)
        .ok_or_else(stale_binding)?;
    declaration
        .members
        .iter()
        .map(|member| {
            let id = if member.module == owner.module {
                owner.receipt
            } else {
                receipt
                    .dependencies
                    .iter()
                    .find(|(module, _)| *module == member.module)
                    .map(|(_, id)| *id)
                    .ok_or_else(invalid)?
            };
            let activation = snapshot
                .active
                .iter()
                .find(|activation| activation.receipt == id)
                .ok_or_else(|| activation_rejected(LifecycleCause::DependencyInactive))?;
            Ok(ContributionBinding {
                scope: owner.scope.clone(),
                module: member.module.clone(),
                receipt: id,
                activation: activation.id,
                contribution: ContributionKey {
                    kind: member.kind.into(),
                    name: ContributionName::try_new(&member.name).map_err(|_| invalid())?,
                },
            })
        })
        .collect()
}

fn add_member(
    members: &mut Vec<MemberBinding>,
    snapshot: &Snapshot,
    binding: ContributionBinding,
    profile: Option<&ContributionBinding>,
) -> Result<()> {
    if let Some(known) = members.iter_mut().find(|known| known.binding == binding) {
        known.profiles.extend(profile.cloned());
        return Ok(());
    }
    let receipt = snapshot.receipt(binding.receipt).ok_or_else(invalid)?;
    members.push(MemberBinding {
        artifact: receipt.artifact.clone(),
        profiles: profile.cloned().into_iter().collect(),
        binding,
    });
    Ok(())
}

fn declares(
    receipt: &Receipt,
    scope: &InstallScope,
    contribution: &ContributionKey,
) -> Result<bool> {
    Ok(locked_node(receipt, scope)?
        .contributions()
        .iter()
        .any(|item| item.key == *contribution))
}

struct Installation {
    ids: Vec<ReceiptId>,
    publication: Publication,
}

#[implements("FR-200-AC-7", "FR-201-AC-3")]
fn assignments_for(plan: &InstallPlan, module: &ModuleId) -> Vec<crate::RootAssignment> {
    plan.assignments
        .iter()
        .filter(|item| &item.module == module)
        .cloned()
        .collect()
}

struct Prepared<'a, M> {
    approval: Option<RegisteredApproval>,
    node: &'a LockedArtifact,
    stage: Sealed<'a>,
    origin: &'a ArtifactOrigin,
    manifest: M,
}

fn current_authorization(
    authority: &dyn AuthorityRead,
    request: ArtifactRequest<'_>,
    approval: Option<&RegisteredApproval>,
) -> Result<TrustId> {
    match approval {
        Some(approval) => authority.registered_authorization(request, approval),
        None => authority.authorization(request),
    }
}

enum Sealed<'a> {
    Package(Stage),
    Link(&'a Stage),
    Retained {
        pin: ArtifactPin,
        seal: ArtifactDigest,
    },
}

impl Sealed<'_> {
    fn private_stage(&self) -> Option<&Stage> {
        match self {
            Self::Package(stage) => Some(stage),
            Self::Link(stage) => Some(stage),
            Self::Retained { .. } => None,
        }
    }

    fn content(&self) -> PathBuf {
        match self {
            Self::Package(stage) => stage.content(),
            Self::Link(stage) => stage.content(),
            Self::Retained { pin, .. } => pin.content().to_owned(),
        }
    }

    fn seal(&self) -> &ArtifactDigest {
        match self {
            Self::Package(stage) => &stage.seal,
            Self::Link(stage) => &stage.seal,
            Self::Retained { seal, .. } => seal,
        }
    }
}

fn link_node(lock: &ResolutionLock) -> Result<&LockedArtifact> {
    let [module] = lock.roots() else {
        return Err(approval_required());
    };
    lock.artifacts()
        .iter()
        .find(|item| &item.identity().module == module)
        .ok_or_else(invalid)
}

fn validate_release(
    lock: &ResolutionLock,
    node: &LockedArtifact,
    release: &CatalogRelease,
) -> Result<()> {
    let identity = node.identity();
    let expected: BTreeSet<_> = release
        .dependencies
        .iter()
        .map(|item| &item.module)
        .chain(
            release
                .members()
                .map(|member| &member.module)
                .filter(|module| *module != &identity.module),
        )
        .collect();
    if !release.artifacts.iter().any(|artifact| {
        artifact.platform == identity.platform && artifact.digest == identity.digest
    }) || !expected.into_iter().eq(node.dependencies())
        || release.dependencies.iter().any(|requirement| {
            !lock
                .artifacts()
                .iter()
                .find(|item| item.identity().module == requirement.module)
                .is_some_and(|item| {
                    requirement.version.matches(&item.identity().version)
                        && requirement
                            .source
                            .as_ref()
                            .is_none_or(|source| source == &item.identity().source)
                })
        })
    {
        return Err(LifecycleError::new(
            LifecycleCode::ResolutionConflict,
            "Locked artifact or dependencies disagree with the exact release.",
        ));
    }
    Ok(())
}

fn index(length: usize) -> Result<u32> {
    u32::try_from(length).map_err(|_| storage())
}

pub(super) fn approval_required() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ApprovalRequired,
        "Explicit approval of the exact scoped module plan is required.",
    )
}

pub(super) fn withdrawn_release() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ReleaseWithdrawn,
        "This release was withdrawn by its catalog.",
    )
}

#[implements("FR-203-AC-1", "FR-203-AC-6")]
fn reject_withdrawn(
    scope: &InstallScope,
    registration: Option<&[u8; 32]>,
    identity: &ArtifactIdentity,
) -> Result<()> {
    if let Some(record) = crate::withdrawal::decision(scope.state_root(), registration, identity)
        .map_err(|_| invalid())?
    {
        return Err(LifecycleError::withdrawn(&record));
    }
    Ok(())
}

fn receipt_missing() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ReceiptMissing,
        "An exact scoped receipt is missing.",
    )
}

fn stale_binding() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ActivationStale,
        "The selected module activation is stale.",
    )
}

fn activation_rejected(cause: LifecycleCause) -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ActivationRejected,
        match cause {
            LifecycleCause::ReservedRoute => "The host reserves a proposed command route.",
            LifecycleCause::RouteConflict => "Another active module owns a proposed command route.",
            LifecycleCause::ModuleConflict => "The selection names two receipts of one module.",
            _ => "An exact dependency receipt is inactive and was not selected.",
        },
    )
    .with_cause(cause)
}

fn trust_is_current(activation: &Activation, current: &BTreeMap<ReceiptId, TrustId>) -> bool {
    activation
        .trust
        .iter()
        .all(|(receipt, trust)| current.get(receipt) == Some(trust))
}

fn superseded_trust() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::TrustDenied,
        "The selected activation or a pinned dependency requires explicit reactivation under current trust.",
    )
}

/// Places an admission refusal of retained content in the rollback order.
fn retained_refusal(error: LifecycleError) -> LifecycleError {
    match error.cause() {
        Some(LifecycleCause::Manifest(
            ManifestErrorCode::UnsupportedManifest
            | ManifestErrorCode::IncompatibleHost
            | ManifestErrorCode::IncompatiblePlatform
            | ManifestErrorCode::IncompatibleProtocol,
        )) => LifecycleError::new(
            LifecycleCode::IncompatibleCandidate,
            "A selected receipt is incompatible with the current host.",
        ),
        Some(LifecycleCause::Manifest(ManifestErrorCode::ReservedRoute)) => {
            activation_rejected(LifecycleCause::ReservedRoute)
        }
        _ => error,
    }
}

fn admission_mismatch() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::AdmissionRejected,
        "Admitted declarations differ from the exact lock or retained manifest.",
    )
    .with_cause(LifecycleCause::LockMismatch)
}

fn stale(current: GenerationId, plan: &ScopePlan) -> Result<()> {
    if current == plan.generation {
        Ok(())
    } else {
        Err(scope_changed())
    }
}

fn scope_changed() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ScopeChanged,
        "The module scope or generation changed after selection.",
    )
}

fn cancellation(control: &dyn LifecycleControl) -> Result<()> {
    if control.cancelled() {
        Err(LifecycleError::new(
            LifecycleCode::OperationCancelled,
            "Module operation was cancelled.",
        ))
    } else {
        Ok(())
    }
}

fn receipt_closure(snapshot: &Snapshot, root: ReceiptId) -> Result<BTreeSet<ReceiptId>> {
    let mut closure = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if closure.insert(id) {
            let receipt = snapshot.receipt(id).ok_or_else(receipt_missing)?;
            pending.extend(receipt.dependencies.iter().map(|(_, id)| *id));
        }
    }
    Ok(closure)
}

/// Whether every active receipt's exact dependency closure is active too.
fn dependencies_active(snapshot: &Snapshot) -> Result<bool> {
    let selected: BTreeSet<_> = snapshot.active.iter().map(|item| item.receipt).collect();
    for id in &selected {
        if !receipt_closure(snapshot, *id)
            .map_err(|_| invalid())?
            .is_subset(&selected)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn validate_active(snapshot: &Snapshot, key: [u8; 32]) -> Result<()> {
    let mut modules = BTreeSet::new();
    let mut ids = BTreeSet::new();
    if !dependencies_active(snapshot)? {
        return Err(invalid());
    }
    for activation in &snapshot.active {
        let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
        let closure = receipt_closure(snapshot, activation.receipt).map_err(|_| invalid())?;
        if !super::invariants::valid_activation(
            &activation.id.scope,
            &key,
            activation.id.generation.0,
            snapshot.id.0,
            activation.trust.iter().map(|(_, trust)| trust.0),
        ) || receipt.artifact.module != activation.module
            || !modules.insert(&activation.module)
            || !ids.insert(activation.id)
            || !closure
                .into_iter()
                .eq(activation.trust.iter().map(|(id, _)| *id))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn validate_snapshot(snapshot: &Snapshot, scope: &InstallScope) -> Result<()> {
    let key = scope_key(scope)?;
    let mut ids = BTreeSet::new();
    for receipt in &snapshot.receipts {
        let linked = matches!(receipt.origin, ArtifactOrigin::Link { .. });
        if linked != (receipt.artifact.source.as_str() == crate::official::LINK_SOURCE_ID)
            || matches!(&receipt.origin, ArtifactOrigin::Link { directory } if !directory.is_absolute()
                || directory.components().any(|part| matches!(part, std::path::Component::CurDir | std::path::Component::ParentDir)))
        {
            return Err(invalid());
        }
        if receipt.verification.0 == 0
            || receipt.id.scope != key
            || receipt.id.generation.0 == 0
            || receipt.id.generation > snapshot.id
            || !ids.insert(receipt.id)
        {
            return Err(invalid());
        }
        let lock =
            ResolutionLock::decode(receipt.lock.get().as_bytes(), scope).map_err(|_| invalid())?;
        super::receipt::check_assignments(receipt, &lock)?;
        for id in receipt_closure(snapshot, receipt.id).map_err(|_| invalid())? {
            let descendant = snapshot.receipt(id).ok_or_else(invalid)?;
            let node = lock
                .artifacts()
                .iter()
                .find(|node| node.identity() == &descendant.artifact)
                .ok_or_else(invalid)?;
            if !node
                .dependencies()
                .iter()
                .eq(descendant.dependencies.iter().map(|(module, _)| module))
            {
                return Err(invalid());
            }
            for (module, dependency) in &descendant.dependencies {
                let target = snapshot.receipt(*dependency).ok_or_else(invalid)?;
                if dependency >= &id
                    || target.artifact.module != *module
                    || !lock
                        .artifacts()
                        .iter()
                        .any(|item| item.identity() == &target.artifact)
                {
                    return Err(invalid());
                }
            }
        }
    }
    validate_active(snapshot, key)
}

#[implements("FR-200-AC-6", "FR-062-AC-8")]
fn route_owners(
    snapshot: &Snapshot,
    scope: &InstallScope,
) -> Result<BTreeMap<ContributionName, ModuleId>> {
    let mut result = BTreeMap::new();
    let mut owners: Vec<_> = snapshot.active.iter().collect();
    owners.sort_by_key(|active| active.id.generation);
    for activation in owners {
        let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
        let node = locked_node(receipt, scope)?;
        for entry in node
            .contributions()
            .iter()
            .filter(|item| item.key.kind == ContributionKind::Command)
        {
            if let Some(previous) = result.insert(entry.key.name.clone(), activation.module.clone())
            {
                return Err(
                    activation_rejected(LifecycleCause::RouteConflict).with_module(&previous)
                );
            }
        }
    }
    Ok(result)
}
