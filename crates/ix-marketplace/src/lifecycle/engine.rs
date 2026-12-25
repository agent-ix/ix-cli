// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped lifecycle transitions and short authorization leases.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use serde_json::value::RawValue;

use super::artifact::{ArtifactLimits, Stage, mismatch, unsafe_artifact};
use super::model::{
    Activation, ActivationId, Admission, AdmissionContext, ArtifactAccess, ArtifactOrigin,
    ArtifactProvider, ArtifactRequest, Authority, AuthorityRead, CommitPhase, ContributionBinding,
    FailurePoint, GenerationId, LifecycleCode, LifecycleControl, LifecycleError, ModuleListing,
    Publication, Receipt, ReceiptId, Result, TrustId, invalid, storage,
};
use super::store::{Snapshot, Store, scope_key};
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

/// Exact install or link selection presented to the host's approval provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallPlan {
    scope: ScopePlan,
    lock: ResolutionLock,
    activate: bool,
    origin: ArtifactOrigin,
}

impl InstallPlan {
    /// Scope and predecessor covered by approval.
    #[must_use]
    pub fn scope(&self) -> &ScopePlan {
        &self.scope
    }

    /// Complete exact closure presented for approval.
    #[must_use]
    pub fn lock(&self) -> &ResolutionLock {
        &self.lock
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
    _guard: File,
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
    _authority: Box<dyn AuthorityRead + 'a>,
    _gate: File,
    pin: ArtifactPin,
}

impl ReceiptLease<'_> {
    /// Starts the operation under current authority and transfers the content pin.
    ///
    /// # Errors
    /// Returns the caller's start error if the operation cannot begin.
    pub fn start<T>(
        self,
        start: impl FnOnce(&ArtifactPin) -> Result<T>,
    ) -> Result<(T, ArtifactPin)> {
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
    reservations: &'a BTreeSet<ContributionName>,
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
        reservations: &'a BTreeSet<ContributionName>,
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

    /// Takes an explicit immutable snapshot of a development directory.
    ///
    /// # Errors
    /// Returns a typed artifact or storage condition for an unfit candidate.
    pub fn capture_link(
        &self,
        directory: &Path,
        control: &dyn LifecycleControl,
    ) -> Result<LinkCandidate> {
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
    pub fn plan(
        &self,
        lock: ResolutionLock,
        activate: bool,
        link: Option<&LinkCandidate>,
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
        Ok(InstallPlan {
            scope: self.scope_plan()?,
            lock,
            activate,
            origin,
        })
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
    pub fn install(
        &self,
        plan: &InstallPlan,
        approval: &InstallApproval,
        link: Option<LinkCandidate>,
        access: ArtifactAccess,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        if &approval.0 != plan || plan.scope.scope != *self.store.scope() {
            return Err(approval_required());
        }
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
        let prepared = self.prepare(plan, link.as_ref(), link_binding, access, adapter, control)?;
        cancellation(control)?;
        let trust = self.authority.read()?;
        self.store.initialize()?;
        let _root = self.store.root_guard()?;
        let _writer = self.store.writer()?;
        let mut snapshot = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(snapshot.id, &plan.scope)?;
        for item in &prepared {
            trust.authorization(self.request(item.node.identity(), item.origin))?;
        }
        cancellation(control)?;
        self.store.enroll::<A::Manifest>()?;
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

    fn snapshot(&self, gate: bool) -> Result<Snapshot<A::Manifest>> {
        let snapshot = self.store.snapshot(gate)?;
        validate_snapshot(&snapshot, self.store.scope())?;
        Ok(snapshot)
    }

    fn install_retry(
        &self,
        plan: &InstallPlan,
        snapshot: &Snapshot<A::Manifest>,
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
            if receipt.artifact != *node.identity()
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
            self.authority.read()?.authorization(request)?;
            let stage = match link {
                Some(link) => Sealed::Link(&link.stage),
                None => {
                    let release = self.artifacts.release(request, access)?;
                    validate_release(&plan.lock, node, &release)?;
                    if let Some(retained) = self.retained_candidate(request)? {
                        retained
                    } else {
                        Sealed::Package(Stage::package(
                            &self.store.stage_directory()?,
                            self.artifacts.open(request, access)?,
                            &node.identity().digest,
                            self.limits,
                        )?)
                    }
                }
            };
            control
                .checkpoint(FailurePoint::Staged)
                .map_err(|_| storage())?;
            let mut admitted = admission.admit(
                AdmissionContext {
                    scope: self.store.scope(),
                    reserved_roots: self.reservations,
                },
                node.identity(),
                &stage.content(),
            )?;
            if !canonicalize_contributions(&mut admitted.contributions)
                || admitted.contributions != node.contributions()
            {
                return Err(LifecycleError::new(
                    LifecycleCode::AdmissionRejected,
                    "Admitted contributions differ from the exact lock.",
                ));
            }
            prepared.push(Prepared {
                node,
                stage,
                origin,
                manifest: admitted.manifest,
            });
        }
        Ok(prepared)
    }

    fn retained_candidate(&self, request: ArtifactRequest<'_>) -> Result<Option<Sealed<'static>>> {
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let Some(receipt) = snapshot.receipts.iter().find(|receipt| {
            receipt.artifact == *request.identity && receipt.origin == *request.origin
        }) else {
            return Ok(None);
        };
        let (guard, path) = self.store.pin(&receipt.seal, self.limits)?;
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
        snapshot: &mut Snapshot<A::Manifest>,
        prepared: &[Prepared<'_, A::Manifest>],
        lock: &ResolutionLock,
        trust: &dyn AuthorityRead,
        control: &dyn LifecycleControl,
    ) -> Result<Installation> {
        let predecessor = snapshot.id;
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
            self.store
                .commit(predecessor, snapshot, publication, control)?
        } else {
            publication
        };
        Ok(Installation { ids, publication })
    }

    fn select_receipt(
        &self,
        snapshot: &mut Snapshot<A::Manifest>,
        predecessor: GenerationId,
        item: &Prepared<'_, A::Manifest>,
        dependencies: Vec<(ModuleId, ReceiptId)>,
        lock: &RawValue,
        trust: &dyn AuthorityRead,
    ) -> Result<ReceiptId> {
        if let Some(receipt) = snapshot.receipts.iter().find(|receipt| {
            receipt.artifact == *item.node.identity()
                && receipt.origin == *item.origin
                && receipt.dependencies == dependencies
                && &receipt.seal == item.stage.seal()
                && receipt.manifest == item.manifest
        }) {
            self.store.verify(&receipt.seal, self.limits)?;
            return Ok(receipt.id);
        }
        if snapshot.id == predecessor {
            snapshot.id = self.store.allocate(snapshot.id)?;
        }
        let verification = trust.authorization(self.request(item.node.identity(), item.origin))?;
        if let Some(stage) = item.stage.private_stage() {
            self.store.promote(stage, self.limits)?;
        } else {
            self.store.verify(item.stage.seal(), self.limits)?;
        }
        let id = ReceiptId {
            scope: scope_key(self.store.scope())?,
            generation: snapshot.id,
            index: index(snapshot.receipts.len())?,
        };
        snapshot.receipts.push(Receipt {
            id,
            artifact: item.node.identity().clone(),
            origin: item.origin.clone(),
            verification,
            seal: item.stage.seal().clone(),
            manifest: item.manifest.clone(),
            lock: lock.to_owned(),
            dependencies,
        });
        Ok(id)
    }

    fn activate(
        &self,
        mut snapshot: Snapshot<A::Manifest>,
        ids: &[ReceiptId],
        authority: &dyn AuthorityRead,
        force: bool,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        let predecessor = snapshot.id;
        let mut modules = BTreeSet::new();
        let mut proposed = Vec::new();
        for id in ids {
            let receipt = snapshot.receipt(*id).ok_or_else(receipt_missing)?;
            if !modules.insert(receipt.artifact.module.clone()) {
                return Err(activation_rejected());
            }
            let trust = self.activation_trust(&snapshot, *id, authority)?;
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
            return Ok(Publication {
                generation: predecessor,
                phase: CommitPhase::Unchanged,
                receipts: ids.to_owned(),
            });
        }
        cancellation(control)?;
        let id = self.store.allocate(predecessor)?;
        for mut activation in proposed {
            snapshot
                .active
                .retain(|current| current.module != activation.module);
            activation.id.generation = id;
            snapshot.active.push(activation);
        }
        snapshot
            .active
            .sort_unstable_by(|left, right| left.module.cmp(&right.module));
        snapshot.id = id;
        validate_active(&snapshot, scope_key(self.store.scope())?)
            .map_err(|_| activation_rejected())?;
        self.check_registries(&snapshot)?;
        self.store.commit(
            predecessor,
            &snapshot,
            Publication {
                generation: id,
                phase: CommitPhase::Active,
                receipts: ids.to_owned(),
            },
            control,
        )
    }

    #[implements("FR-062-AC-8")]
    fn check_registries(&self, snapshot: &Snapshot<A::Manifest>) -> Result<()> {
        let own = route_owners(snapshot, self.store.scope())?;
        if own.iter().any(|root| self.reservations.contains(root)) {
            return Err(activation_rejected());
        }
        for store in self.store.related()? {
            let gate = store.read_guard()?;
            let related: Snapshot<A::Manifest> = store.snapshot(gate.is_some())?;
            validate_snapshot(&related, store.scope())?;
            if route_owners(&related, store.scope())?
                .iter()
                .any(|root| own.contains(root))
            {
                return Err(activation_rejected());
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
        plan: &ScopePlan,
        ids: &[ReceiptId],
        authorize: impl FnOnce(&ScopePlan, &[ReceiptId]) -> bool,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        self.selected(plan, ids, authorize)?;
        let adapter = self.require_admission()?;
        let trust = self.authority.read()?;
        self.store.initialize()?;
        let _root = self.store.root_guard()?;
        let _writer = self.store.writer()?;
        let snapshot = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(snapshot.id, plan)?;
        let mut closure = BTreeSet::new();
        for id in ids {
            closure.extend(receipt_closure(&snapshot, *id)?);
        }
        for id in &closure {
            let receipt = snapshot.receipt(*id).ok_or_else(receipt_missing)?;
            trust.authorization(self.request(&receipt.artifact, &receipt.origin))?;
        }
        let verified: Vec<_> = closure
            .iter()
            .map(|id| {
                let receipt = snapshot.receipt(*id).ok_or_else(receipt_missing)?;
                Ok((receipt, self.store.verify(&receipt.seal, self.limits)?))
            })
            .collect::<Result<_>>()?;
        for (receipt, content) in verified {
            adapter.admit(
                AdmissionContext {
                    scope: self.store.scope(),
                    reserved_roots: self.reservations,
                },
                &receipt.artifact,
                &content,
            )?;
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
        plan: &ScopePlan,
        ids: &[ReceiptId],
        authorize: impl FnOnce(&ScopePlan, &[ReceiptId]) -> bool,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        self.selected(plan, ids, authorize)?;
        let visible = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(visible.id, plan)?;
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
        self.store.initialize()?;
        let _root = self.store.root_guard()?;
        let _writer = self.store.writer()?;
        let mut snapshot = {
            let gate = self.store.read_guard()?;
            self.snapshot(gate.is_some())?
        };
        stale(snapshot.id, plan)?;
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
        let removed = snapshot
            .receipts
            .iter()
            .filter(|receipt| ids.contains(&receipt.id))
            .map(|receipt| receipt.id)
            .collect();
        snapshot
            .receipts
            .retain(|receipt| !ids.contains(&receipt.id));
        snapshot
            .active
            .retain(|activation| !ids.contains(&activation.receipt));
        cancellation(control)?;
        snapshot.id = self.store.allocate(predecessor)?;
        self.store.commit(
            predecessor,
            &snapshot,
            Publication {
                generation: snapshot.id,
                phase: CommitPhase::Removed,
                receipts: removed,
            },
            control,
        )
    }

    fn selected(
        &self,
        plan: &ScopePlan,
        ids: &[ReceiptId],
        authorize: impl FnOnce(&ScopePlan, &[ReceiptId]) -> bool,
    ) -> Result<()> {
        if plan.scope != *self.store.scope() || ids.is_empty() || !authorize(plan, ids) {
            return Err(approval_required());
        }
        Ok(())
    }

    /// Repairs only the existing authoritative generation and pending publication.
    ///
    /// # Errors
    /// Returns a typed reference, retirement or storage failure.
    #[implements("FR-063-AC-8")]
    pub fn repair(&self, control: &dyn LifecycleControl) -> Result<Publication> {
        self.store
            .repair(control, |snapshot: &Snapshot<A::Manifest>| {
                validate_snapshot(snapshot, self.store.scope())
            })
    }

    /// Reclaims unreachable content and abandoned staging under publication guards.
    ///
    /// # Errors
    /// Refuses to reclaim shared content if any enrolled scope cannot be read safely.
    pub fn reclaim(&self) -> Result<()> {
        self.store.reclaim(validate_snapshot::<A::Manifest>)
    }

    /// Lists retained receipts from one committed generation without repair or remote I/O.
    ///
    /// # Errors
    /// Returns a typed state or publication error when the scope cannot be read.
    #[implements("FR-119-AC-1", "FR-119-AC-2", "FR-119-AC-3")]
    pub fn list(&self) -> Result<Vec<ModuleListing>> {
        let authority = self.authority.read();
        let gate = self.store.read_guard()?;
        let snapshot = self.snapshot(gate.is_some())?;
        let mut rows = Vec::new();
        for receipt in &snapshot.receipts {
            let activation = snapshot
                .active
                .iter()
                .find(|item| item.receipt == receipt.id);
            let ineligible = activation.and_then(|activation| {
                authority
                    .as_ref()
                    .map_err(|error| error.code())
                    .and_then(|authority| {
                        self.check_activation(&snapshot, activation, authority.as_ref())
                            .map_err(|error| error.code())
                    })
                    .err()
            });
            rows.push(ModuleListing {
                artifact: receipt.artifact.clone(),
                receipt: receipt.id,
                activation: activation.map(|item| item.id),
                ineligible,
            });
        }
        rows.sort_unstable_by(|left, right| {
            (&left.artifact.module, left.receipt).cmp(&(&right.artifact.module, right.receipt))
        });
        Ok(rows)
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

    /// Acquires final authority for a selected executable or data contribution.
    ///
    /// # Errors
    /// Denies an inactive, stale, revoked or corrupted binding before start.
    #[implements("FR-064-AC-1", "FR-064-AC-2", "FR-064-AC-5")]
    pub fn authorize(&self, binding: &ContributionBinding) -> Result<ReceiptLease<'_>> {
        self.authorize_start(binding, None)
    }

    /// Acquires final authority for one operation on a selected command binding.
    ///
    /// # Errors
    /// Denies unapproved authority before credential lookup or provider dispatch.
    #[implements("FR-064-AC-4", "FR-064-AC-6")]
    pub fn authorize_broker(
        &self,
        binding: &ContributionBinding,
        grant: &str,
        operation: &str,
    ) -> Result<ReceiptLease<'_>> {
        self.authorize_start(binding, Some((grant, operation)))
    }

    fn authorize_start(
        &self,
        binding: &ContributionBinding,
        broker: Option<(&str, &str)>,
    ) -> Result<ReceiptLease<'_>> {
        if binding.scope != *self.store.scope() {
            return Err(stale_binding());
        }
        let _adapter = self.require_admission()?;
        let authority = self.authority.read()?;
        let gate = self.store.read_guard()?.ok_or_else(stale_binding)?;
        let snapshot = self.snapshot(true)?;
        let activation = snapshot
            .active
            .iter()
            .find(|activation| {
                activation.module == binding.module
                    && activation.receipt == binding.receipt
                    && activation.id == binding.activation
            })
            .ok_or_else(stale_binding)?;
        self.check_activation(&snapshot, activation, authority.as_ref())?;
        let receipt = snapshot
            .receipt(binding.receipt)
            .ok_or_else(stale_binding)?;
        if !declares(receipt, self.store.scope(), &binding.contribution)? {
            return Err(stale_binding());
        }
        if let Some((grant, operation)) = broker {
            if binding.contribution.kind != ContributionKind::Command {
                return Err(LifecycleError::new(
                    LifecycleCode::CapabilityDenied,
                    "The binding is not a command.",
                ));
            }
            authority.broker(binding, grant, operation)?;
        }
        let (guard, path) = self.store.pin(&receipt.seal, self.limits)?;
        Ok(ReceiptLease {
            _authority: authority,
            _gate: gate,
            pin: ArtifactPin {
                _guard: guard,
                path,
            },
        })
    }

    fn activation_trust(
        &self,
        snapshot: &Snapshot<A::Manifest>,
        id: ReceiptId,
        authority: &dyn AuthorityRead,
    ) -> Result<Vec<(ReceiptId, TrustId)>> {
        receipt_closure(snapshot, id)?
            .into_iter()
            .map(|id| {
                let receipt = snapshot.receipt(id).ok_or_else(invalid)?;
                Ok((
                    id,
                    authority.authorization(self.request(&receipt.artifact, &receipt.origin))?,
                ))
            })
            .collect()
    }

    fn check_activation(
        &self,
        snapshot: &Snapshot<A::Manifest>,
        activation: &Activation,
        authority: &dyn AuthorityRead,
    ) -> Result<()> {
        if self.activation_trust(snapshot, activation.receipt, authority)? != activation.trust {
            return Err(LifecycleError::new(
                LifecycleCode::TrustDenied,
                "The activation's original trust authorization is no longer current.",
            ));
        }
        for (id, _) in &activation.trust {
            let receipt = snapshot.receipt(*id).ok_or_else(invalid)?;
            self.store.verify(&receipt.seal, self.limits)?;
        }
        Ok(())
    }
}

fn declares<M>(
    receipt: &Receipt<M>,
    scope: &InstallScope,
    contribution: &ContributionKey,
) -> Result<bool> {
    let lock =
        ResolutionLock::decode(receipt.lock.get().as_bytes(), scope).map_err(|_| invalid())?;
    let node = lock
        .artifacts()
        .iter()
        .find(|node| node.identity() == &receipt.artifact)
        .ok_or_else(invalid)?;
    Ok(node
        .contributions()
        .iter()
        .any(|item| item.key == *contribution))
}

struct Installation {
    ids: Vec<ReceiptId>,
    publication: Publication,
}

struct Prepared<'a, M> {
    node: &'a LockedArtifact,
    stage: Sealed<'a>,
    origin: &'a ArtifactOrigin,
    manifest: M,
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

fn approval_required() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ApprovalRequired,
        "Explicit approval of the exact scoped module plan is required.",
    )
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

fn activation_rejected() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ActivationRejected,
        "The proposed registry or dependency receipt selection conflicts.",
    )
}

fn stale(current: GenerationId, plan: &ScopePlan) -> Result<()> {
    if current == plan.generation {
        Ok(())
    } else {
        Err(LifecycleError::new(
            LifecycleCode::ScopeChanged,
            "The module generation changed after planning.",
        ))
    }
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

fn receipt_closure<M>(snapshot: &Snapshot<M>, root: ReceiptId) -> Result<BTreeSet<ReceiptId>> {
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

fn validate_active<M>(snapshot: &Snapshot<M>, key: [u8; 32]) -> Result<()> {
    let mut modules = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let selected: BTreeSet<_> = snapshot.active.iter().map(|item| item.receipt).collect();
    for activation in &snapshot.active {
        let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
        let closure = receipt_closure(snapshot, activation.receipt).map_err(|_| invalid())?;
        if activation.id.scope != key
            || activation.id.generation.0 == 0
            || activation.id.generation > snapshot.id
            || receipt.artifact.module != activation.module
            || !modules.insert(&activation.module)
            || !ids.insert(activation.id)
            || !closure.is_subset(&selected)
            || !closure
                .into_iter()
                .eq(activation.trust.iter().map(|(id, _)| *id))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

fn validate_snapshot<M>(snapshot: &Snapshot<M>, scope: &InstallScope) -> Result<()> {
    let key = scope_key(scope)?;
    let mut ids = BTreeSet::new();
    for receipt in &snapshot.receipts {
        if receipt.id.scope != key
            || receipt.id.generation.0 == 0
            || receipt.id.generation > snapshot.id
            || !ids.insert(receipt.id)
        {
            return Err(invalid());
        }
        let lock =
            ResolutionLock::decode(receipt.lock.get().as_bytes(), scope).map_err(|_| invalid())?;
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
                if dependency >= &id || target.artifact.module != *module {
                    return Err(invalid());
                }
            }
        }
    }
    validate_active(snapshot, key)
}

fn route_owners<M>(
    snapshot: &Snapshot<M>,
    scope: &InstallScope,
) -> Result<BTreeSet<ContributionName>> {
    let mut result = BTreeSet::new();
    for activation in &snapshot.active {
        let receipt = snapshot.receipt(activation.receipt).ok_or_else(invalid)?;
        let lock =
            ResolutionLock::decode(receipt.lock.get().as_bytes(), scope).map_err(|_| invalid())?;
        let node = lock
            .artifacts()
            .iter()
            .find(|node| node.identity() == &receipt.artifact)
            .ok_or_else(invalid)?;
        for entry in node
            .contributions()
            .iter()
            .filter(|item| item.key.kind == ContributionKind::Command)
        {
            if !result.insert(entry.key.name.clone()) {
                return Err(activation_rejected());
            }
        }
    }
    Ok(result)
}
