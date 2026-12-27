// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable operator trust decisions and operation grants.
//!
//! A lease holds the shared lock on `authority.lock`. Every change takes it
//! exclusively before any other lifecycle lock, then holds the root publication
//! guard until its write is durable. The state root needs stable file identity,
//! shared and exclusive locks, atomic replacement, and durable file and directory
//! sync. Quiesce all readers and writers before restoring any part of the root.
//!
//! A live lease refuses a new start if its lock or record has changed. An
//! operation already started may finish. A fresh reader requires valid current
//! authority. [`AuthorityStore::repair`] can restore a missing lock after
//! validating state. It cannot restore approval or establish the freshness of
//! an internally consistent v1 backup. Establish freshness independently
//! before putting a restored root back into service.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ix_module::protocol::Operation;
use ix_trace_rs::implements;
use serde::{Deserialize, Deserializer, Serialize, de};

use super::model::{
    ActivationId, ArtifactOrigin, ArtifactRequest, Authority, AuthorityRead, ContributionBinding,
    LifecycleCause, LifecycleCode, LifecycleError, ReceiptId, Result, TrustId, invalid, storage,
};
use super::store::{
    Snapshot, create_lock, ensure_dir, highest_trust, is_current, lifecycle_directory, open_read,
    owner_only, quiesced, read, root_guard, scope_key, write,
};
use crate::execution::OperationGrant;
use crate::{
    ArtifactDigest, ArtifactIdentity, CatalogSourceId, ContributionKind, ContributionName,
    InstallScope, ModuleId, PublisherId,
};

use super::{InstallApproval, InstallPlan};

const LEGACY_FORMAT: u8 = 1;
const REGISTERED_FORMAT: u8 = 2;
pub(crate) const FORMAT: u8 = if super::window::CATALOG_WRITER {
    REGISTERED_FORMAT
} else {
    LEGACY_FORMAT
};
const MAX_AUDIENCE_BYTES: usize = 2_048;

/// Operator-issued grant serial.
///
/// A removed serial is not issued again while the authority record exists. A
/// grant also names its exact activation, so a serial issued again after the
/// record was lost restores no earlier grant.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct GrantId(pub u64);

/// One operator decision to trust an exact artifact in one scope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrustDecision {
    /// Authorization referenced by receipts and activations.
    pub id: TrustId,
    /// Canonical project of a project scope, or `None` for the user scope.
    pub project: Option<PathBuf>,
    /// Exact trusted artifact.
    pub artifact: ArtifactIdentity,
    /// Catalog or linked provenance covered by the decision.
    pub origin: ArtifactOrigin,
}

/// Catalog provenance and privileges covered by one exact operator trust decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredApproval {
    /// Binding of the exact configured source, including its location.
    pub registration: [u8; 32],
    /// Provenance classification recorded in the approved plan.
    pub party: crate::ModuleOrigin,
    /// Review of the exact selected version, if recorded.
    pub review: Option<crate::ReviewRecord>,
    /// Privileges approved for this exact artifact.
    pub assignments: Vec<crate::RootAssignment>,
}

/// Everything that one operation grant is bound to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GrantBinding {
    /// Canonical project of a project scope, or `None` for the user scope.
    pub project: Option<PathBuf>,
    /// Module that owns the command.
    pub module: ModuleId,
    /// Exact installed receipt.
    pub receipt: ReceiptId,
    /// Exact module activation.
    pub activation: ActivationId,
    /// Command path, beginning with the root.
    pub command: Vec<String>,
    /// Permitted operation and schema version.
    pub operation: Operation,
    /// Approved service audience.
    pub audience: String,
    /// Secret name declared by the module, when the operation uses one.
    pub secret: Option<String>,
}

/// One persisted operation grant.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GrantDecision {
    /// Serial used to revoke the grant.
    pub id: GrantId,
    /// Exact binding of the grant.
    pub binding: GrantBinding,
}

/// Trust decisions and grants recorded for one IX state root.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct AuthorityListing {
    /// Trust decisions in issue order.
    pub trust: Vec<TrustDecision>,
    /// Operation grants in issue order.
    pub grants: Vec<GrantDecision>,
}

impl AuthorityListing {
    /// Whether the listing holds no decision.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.trust.is_empty() && self.grants.is_empty()
    }
}

/// Selection of decisions to withdraw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Revocation {
    /// Every trust decision for artifacts of one source.
    Source(CatalogSourceId),
    /// Every trust decision for modules of one publisher.
    Publisher(PublisherId),
    /// Every trust decision for one artifact digest.
    Artifact(ArtifactDigest),
    /// One operation grant.
    Grant(GrantId),
}

impl Revocation {
    fn trust(&self, decision: &TrustDecision) -> bool {
        match self {
            Self::Source(source) => decision.artifact.source == *source,
            Self::Publisher(publisher) => {
                decision.artifact.module.publisher() == publisher.as_str()
            }
            Self::Artifact(digest) => decision.artifact.digest == *digest,
            Self::Grant(_) => false,
        }
    }

    fn grant(&self, decision: &GrantDecision) -> bool {
        matches!(self, Self::Grant(id) if decision.id == *id)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AuthorityRecord {
    version: u8,
    root: PathBuf,
    /// Highest trust or grant ID that was ever issued.
    serial: u64,
    trust: Vec<TrustDecision>,
    grants: Vec<GrantDecision>,
    #[serde(
        default,
        deserialize_with = "registered_decisions",
        skip_serializing_if = "Option::is_none"
    )]
    registrations: Option<BTreeMap<TrustId, RegisteredApproval>>,
}

fn registered_decisions<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<BTreeMap<TrustId, RegisteredApproval>>, D::Error> {
    struct UniqueDecisions;

    impl<'de> de::Visitor<'de> for UniqueDecisions {
        type Value = BTreeMap<TrustId, RegisteredApproval>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("catalog approvals keyed by unique trust IDs")
        }

        fn visit_map<M: de::MapAccess<'de>>(
            self,
            mut entries: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut decisions = BTreeMap::new();
            while let Some((id, approval)) = entries.next_entry()? {
                if decisions.insert(id, approval).is_some() {
                    return Err(de::Error::custom("duplicate catalog approval trust ID"));
                }
            }
            Ok(decisions)
        }
    }

    deserializer.deserialize_map(UniqueDecisions).map(Some)
}

impl AuthorityRecord {
    fn empty(root: &Path) -> Self {
        Self {
            version: LEGACY_FORMAT,
            root: root.to_owned(),
            serial: 0,
            trust: Vec::new(),
            grants: Vec::new(),
            registrations: None,
        }
    }

    pub(super) fn requires_new_reader(&self) -> bool {
        self.version == REGISTERED_FORMAT
    }

    fn registration(&self, id: TrustId) -> Option<&RegisteredApproval> {
        self.registrations.as_ref()?.get(&id)
    }

    fn validate(&self, root: &Path) -> Result<()> {
        let mut ids = BTreeSet::new();
        let mut issued = self
            .trust
            .iter()
            .map(|item| item.id.0)
            .chain(self.grants.iter().map(|item| item.id.0));
        let formats_valid = match (self.version, &self.registrations) {
            (LEGACY_FORMAT, None) => true,
            (REGISTERED_FORMAT, Some(bindings)) if super::window::CATALOG_WRITER => {
                bindings.iter().all(|(id, approval)| {
                    self.trust.iter().any(|decision| {
                        decision.id == *id
                            && decision.origin == ArtifactOrigin::Catalog
                            && approval.party != crate::ModuleOrigin::Linked
                            && (approval.party != crate::ModuleOrigin::FirstParty
                                || decision.artifact.module.publisher()
                                    == crate::OFFICIAL_PUBLISHER)
                            && (approval.assignments.is_empty()
                                || approval.party == crate::ModuleOrigin::FirstParty
                                    && approval
                                        .assignments
                                        .iter()
                                        .all(|grant| grant.module == decision.artifact.module))
                            && approval
                                .review
                                .as_ref()
                                .is_none_or(|review| review.validate().is_ok())
                    })
                })
            }
            _ => false,
        };
        if !formats_valid
            || self.root != root
            || !issued.all(|id| id != 0 && id <= self.serial && ids.insert(id))
            || !self.grants.iter().all(|item| valid_binding(&item.binding))
            || self.grants.iter().any(|item| {
                let binding = &item.binding;
                let scope = InstallScope::from_stored(root, binding.project.as_deref());
                binding.receipt.scope != binding.activation.scope
                    || binding.receipt.generation.0 == 0
                    || binding.activation.generation < binding.receipt.generation
                    || scope.and_then(|scope| scope_key(&scope).ok()) != Some(binding.receipt.scope)
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// A missing decision is a revocation. A live serial naming a different
    /// artifact, project or approval is corrupt, even in a retired activation.
    pub(super) fn validate_generation(
        &self,
        generation: &Snapshot,
        scope: &InstallScope,
        switching: bool,
    ) -> Result<()> {
        for receipt in &generation.receipts {
            self.check_reference(
                scope,
                receipt,
                receipt.verification,
                generation.requires_new_reader(),
            )?;
        }
        for activation in &generation.active {
            for (id, trust) in &activation.trust {
                self.check_reference(
                    scope,
                    generation.receipt(*id).ok_or_else(invalid)?,
                    *trust,
                    generation.requires_new_reader(),
                )?;
            }
            for grant in self
                .grants
                .iter()
                .filter(|item| item.binding.activation == activation.id)
            {
                let binding = &grant.binding;
                let receipt = generation.receipt(activation.receipt).ok_or_else(invalid)?;
                if binding.module != activation.module || binding.receipt != activation.receipt {
                    return Err(invalid());
                }
                verify_grant(binding, receipt, scope, switching)?;
            }
        }
        Ok(())
    }

    fn check_reference(
        &self,
        scope: &InstallScope,
        receipt: &super::model::Receipt,
        id: TrustId,
        require_registration: bool,
    ) -> Result<()> {
        if id.0 > self.serial
            || self.grants.iter().any(|entry| entry.id.0 == id.0)
            || self.trust.iter().any(|entry| {
                entry.id == id
                    && (entry.project.as_deref() != scope.project_root()
                        || entry.artifact != receipt.artifact
                        || entry.origin != receipt.origin
                        || (require_registration && !self.reference_matches_approval(id, receipt)))
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn reference_matches_approval(&self, id: TrustId, receipt: &super::model::Receipt) -> bool {
        match self.registration(id) {
            Some(approval) => {
                receipt.registration == Some(approval.registration)
                    && receipt.party == approval.party
                    && receipt.review == approval.review
                    && receipt.assignments == approval.assignments
            }
            None => receipt.origin != ArtifactOrigin::Catalog,
        }
    }

    fn issue(&mut self) -> Result<u64> {
        self.serial = self.serial.checked_add(1).ok_or_else(invalid)?;
        Ok(self.serial)
    }

    fn trusted(
        &self,
        request: ArtifactRequest<'_>,
        approval: Option<&RegisteredApproval>,
    ) -> Option<TrustId> {
        super::invariants::trusted(
            self.trust
                .iter()
                .filter(|item| self.registration(item.id) == approval)
                .map(|item| {
                    (
                        item.project.as_deref(),
                        &item.artifact,
                        &item.origin,
                        item.id,
                    )
                }),
            request.scope.project_root(),
            request.identity,
            request.origin,
        )
    }

    fn remember(
        &mut self,
        request: ArtifactRequest<'_>,
        approval: Option<RegisteredApproval>,
    ) -> Result<TrustId> {
        if let Some(id) = self.trusted(request, approval.as_ref()) {
            return Ok(id);
        }
        let id = TrustId(self.issue()?);
        self.trust.push(TrustDecision {
            id,
            project: request.scope.project_root().map(Path::to_owned),
            artifact: request.identity.clone(),
            origin: request.origin.clone(),
        });
        if let Some(binding) = approval {
            self.version = REGISTERED_FORMAT;
            self.registrations
                .get_or_insert_with(BTreeMap::new)
                .insert(id, binding);
        }
        Ok(id)
    }
}

fn verify_grant(
    binding: &GrantBinding,
    receipt: &super::model::Receipt,
    scope: &InstallScope,
    native: bool,
) -> Result<()> {
    let (root, path) = binding.command.split_first().ok_or_else(invalid)?;
    if native {
        let manifest = receipt.native_manifest()?;
        if !manifest
            .commands
            .iter()
            .any(|item| item.root == *root && item.routes.iter().any(|route| route.path == path))
            || binding
                .secret
                .as_ref()
                .is_some_and(|key| !manifest.secrets.iter().any(|item| item.name == *key))
        {
            return Err(invalid());
        }
    }
    let node = super::engine::locked_node(receipt, scope)?;
    if !node.contributions().iter().any(|item| {
        item.key.kind == crate::ContributionKind::Command && item.key.name.as_str() == root
    }) || binding.project.as_deref() != scope.project_root()
    {
        return Err(invalid());
    }

    Ok(())
}

fn valid_binding(binding: &GrantBinding) -> bool {
    !binding.command.is_empty()
        && !binding.audience.is_empty()
        && binding.audience.len() <= MAX_AUDIENCE_BYTES
        && !binding.audience.chars().any(char::is_control)
        && binding
            .secret
            .as_ref()
            .is_none_or(|name| ContributionName::try_new(name).is_ok())
}

/// File-backed operator authority of one IX state root.
#[derive(Clone, Debug)]
pub struct AuthorityStore {
    root: PathBuf,
    directory: PathBuf,
}

impl AuthorityStore {
    /// Opens the authority shared by every scope under the state root of `scope`.
    #[must_use]
    pub fn new(scope: &InstallScope) -> Self {
        let root = scope.state_root().to_owned();
        Self {
            directory: lifecycle_directory(&root),
            root,
        }
    }

    fn record(&self) -> PathBuf {
        self.directory.join("authority.json")
    }

    fn lock(&self) -> PathBuf {
        self.directory.join("authority.lock")
    }

    pub(super) fn window(&self, require_lock: bool) -> Result<Option<AuthorityRecord>> {
        if !exists(&self.record())? {
            return Ok(None);
        }
        if require_lock {
            let _lock = self.open_lock()?;
        }
        Ok(Some(self.load()?))
    }

    fn load(&self) -> Result<AuthorityRecord> {
        let path = self.record();
        let Some(record) = read::<AuthorityRecord>(&path)? else {
            return Ok(AuthorityRecord::empty(&self.root));
        };
        if !owner_only(&path)? {
            return Err(invalid());
        }
        record.validate(&self.root)?;
        Ok(record)
    }

    /// Reads the record under its shared lock.
    ///
    /// The first change creates the lock before the record. An absent record
    /// authorizes nothing and needs no lock, and a record without a lock is damaged.
    #[implements("FR-130-AC-5", "FR-130-AC-6", "FR-130-AC-7")]
    fn lease(&self) -> Result<AuthorityLease> {
        if !exists(&self.record())? {
            return Ok(AuthorityLease {
                record: AuthorityRecord::empty(&self.root),
                lock: None,
            });
        }
        let guard = self.open_lock()?;
        guard.lock_shared().map_err(|_| storage())?;
        Ok(AuthorityLease {
            record: self.load()?,
            lock: Some((guard, self.clone())),
        })
    }

    /// Creates the lock if it is still missing, and returns whether it was.
    ///
    /// A new lock does not exclude a lease or a change that holds a lost one, so
    /// none may be about to start an operation or to write when it appears.
    #[implements("FR-130-AC-8")]
    fn create_lock(&self) -> Result<bool> {
        quiesced(&self.directory, || {
            let missing = !exists(&self.lock())?;
            if missing {
                create_lock(&self.lock())?;
            }
            Ok(missing)
        })
    }

    /// Opens the lock that must exist beside a record.
    fn open_lock(&self) -> Result<File> {
        open_read(&self.lock()).map_err(|error| match error.kind() {
            ErrorKind::NotFound => lock_missing(),
            ErrorKind::InvalidData => invalid(),
            _ => storage(),
        })
    }

    #[implements(
        "FR-130-AC-5",
        "FR-130-AC-6",
        "FR-130-AC-7",
        "FR-130-AC-8",
        "FR-130-AC-9"
    )]
    fn change<T>(&self, edit: impl FnOnce(&mut AuthorityRecord) -> Result<T>) -> Result<T> {
        let _window = super::window::before_write(&self.root)?;
        ensure_dir(&self.directory)?;
        if !exists(&self.record())? && !exists(&self.lock())? {
            self.create_lock()?;
        }
        let guard = self.open_lock()?;
        guard.lock().map_err(|_| storage())?;
        // A new lock file appears only under the root guard. Until the write is
        // durable, no lease can therefore read the previous record under one.
        let _root = root_guard(&self.directory)?;
        if !is_current(&guard, &self.lock())? {
            return Err(lock_missing());
        }
        let mut record = self.load()?;
        if !exists(&self.record())? {
            // A lost record forgot its serial, but retained activations still name its IDs.
            record.serial = highest_trust(&self.directory)?.0;
        }
        let result = edit(&mut record)?;
        record.validate(&self.root)?;
        write(&self.record(), &record)?;
        Ok(result)
    }

    /// Restores the lock file of a valid record and returns whether it was missing.
    ///
    /// Waits for every publication, operation start and authority change in
    /// progress. A lease from before the loss authorizes nothing afterwards.
    ///
    /// # Errors
    /// Returns a typed failure without creating a lock if the record is invalid,
    /// or if the record or an existing lock cannot be read.
    #[implements("FR-130-AC-7", "FR-130-AC-8")]
    pub fn repair(&self) -> Result<bool> {
        let _window = super::window::before_lock_repair(&self.root)?;
        if !exists(&self.record())? {
            return Ok(false);
        }
        self.load()?;
        match self.open_lock() {
            Ok(_) => Ok(false),
            Err(error) if error.cause() == Some(LifecycleCause::AuthorityLockMissing) => {
                self.create_lock()
            }
            Err(error) => Err(error),
        }
    }

    /// Returns every recorded decision.
    ///
    /// # Errors
    /// Returns a typed failure if the record is invalid or cannot be read.
    pub fn listing(&self) -> Result<AuthorityListing> {
        let record = self.lease()?.record;
        Ok(AuthorityListing {
            trust: record.trust,
            grants: record.grants,
        })
    }

    /// Returns the decisions that `selection` would withdraw.
    ///
    /// # Errors
    /// Returns a typed failure if the record is invalid or cannot be read.
    pub fn matching(&self, selection: &Revocation) -> Result<AuthorityListing> {
        let mut listing = self.listing()?;
        listing.trust.retain(|item| selection.trust(item));
        listing.grants.retain(|item| selection.grant(item));
        Ok(listing)
    }

    /// Records an approved trust decision for each exact artifact.
    ///
    /// A current decision keeps its ID.
    ///
    /// # Errors
    /// Returns a typed failure without changing the record.
    #[implements("FR-130-AC-1", "FR-130-AC-2")]
    pub fn trust(&self, requests: &[ArtifactRequest<'_>]) -> Result<Vec<TrustId>> {
        if requests
            .iter()
            .any(|request| matches!(request.origin, ArtifactOrigin::Catalog))
        {
            return Err(super::window::refusal());
        }
        self.change(|record| {
            requests
                .iter()
                .map(|request| record.remember(*request, None))
                .collect()
        })
    }

    /// Records trust for the exact approved install plan and its bound provenance.
    ///
    /// # Errors
    /// Refuses approval for a different plan, state root, or supported writer.
    pub fn trust_install(
        &self,
        plan: &InstallPlan,
        approval: &InstallApproval,
    ) -> Result<Vec<TrustId>> {
        if plan.scope().scope().state_root() != self.root {
            return Err(super::engine::approval_required());
        }
        let requests = plan.approved_catalog_requests(approval)?;
        self.change(|record| {
            requests
                .map(|(request, approval)| record.remember(request, approval))
                .collect()
        })
    }

    /// Refuse an incompatible decision before presenting the operator prompt.
    ///
    /// # Errors
    /// Returns a typed lifecycle failure if an approval cannot be persisted safely.
    #[implements("FR-060-AC-7")]
    pub fn check_approval(&self) -> Result<()> {
        super::window::check(&self.root)
    }

    /// Records an approved grant for one exact command activation.
    ///
    /// # Errors
    /// Returns `capability_denied` for an invalid binding, or a storage failure.
    #[implements("FR-130-AC-3")]
    pub fn grant(&self, binding: GrantBinding) -> Result<GrantId> {
        self.check_approval()?;
        if !valid_binding(&binding) {
            return Err(LifecycleError::new(
                LifecycleCode::CapabilityDenied,
                "The grant binding is invalid.",
            ));
        }
        let scope = InstallScope::from_stored(&self.root, binding.project.as_deref())
            .ok_or_else(invalid)?;
        let store = super::store::Store::new(scope.clone())?;
        self.change(|record| {
            let gate = store.read_guard()?;
            let snapshot = store.snapshot(gate.is_some())?;
            let target = snapshot
                .active
                .iter()
                .find(|activation| {
                    activation.id == binding.activation
                        && activation.receipt == binding.receipt
                        && activation.module == binding.module
                })
                .ok_or_else(invalid)?;
            let receipt = snapshot.receipt(target.receipt).ok_or_else(invalid)?;
            verify_grant(&binding, receipt, &scope, true)?;
            if let Some(current) = record.grants.iter().find(|item| item.binding == binding) {
                return Ok(current.id);
            }
            let id = GrantId(record.issue()?);
            record.grants.push(GrantDecision { id, binding });
            Ok(id)
        })
    }

    /// Withdraws every matching decision and returns what was removed.
    ///
    /// # Errors
    /// Returns a typed failure without changing the record.
    #[implements("FR-130-AC-2", "FR-064-AC-4")]
    pub fn revoke(&self, selection: &Revocation) -> Result<AuthorityListing> {
        if self.matching(selection)?.is_empty() {
            return Ok(AuthorityListing::default());
        }
        self.change(|record| {
            let removed = AuthorityListing {
                trust: record
                    .trust
                    .extract_if(.., |item| selection.trust(item))
                    .collect(),
                grants: record
                    .grants
                    .extract_if(.., |item| selection.grant(item))
                    .collect(),
            };
            if let Some(registrations) = &mut record.registrations {
                for decision in &removed.trust {
                    registrations.remove(&decision.id);
                }
            }
            Ok(removed)
        })
    }
}

fn exists(path: &Path) -> Result<bool> {
    path.try_exists().map_err(|_| storage())
}

struct AuthorityLease {
    record: AuthorityRecord,
    /// The held lock and the root whose decisions were observed.
    lock: Option<(File, AuthorityStore)>,
}

impl AuthorityLease {
    /// Refuse an earlier decision if the record changed under the same lock.
    ///
    /// The caller holds a scope gate, which repair of the lock waits for.
    #[implements("FR-130-AC-4", "FR-130-AC-8", "FR-064-AC-6")]
    fn confirm(&self) -> Result<()> {
        if let Some((guard, store)) = &self.lock {
            if !is_current(guard, &store.lock())? {
                return Err(lock_missing());
            }
            if store.load()? != self.record {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

impl Authority for AuthorityStore {
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>> {
        Ok(Box::new(self.lease()?))
    }
}

impl AuthorityRead for AuthorityLease {
    #[implements("FR-130-AC-8", "FR-064-AC-5")]
    fn confirm_current(&self) -> Result<()> {
        self.confirm()
    }

    fn authorization(&self, request: ArtifactRequest<'_>) -> Result<TrustId> {
        self.confirm()?;
        if request.scope.state_root() != self.record.root {
            return Err(untrusted());
        }
        self.record.trusted(request, None).ok_or_else(untrusted)
    }

    fn registered_authorization(
        &self,
        request: ArtifactRequest<'_>,
        approval: &RegisteredApproval,
    ) -> Result<TrustId> {
        self.confirm()?;
        if request.scope.state_root() != self.record.root
            || *request.origin != ArtifactOrigin::Catalog
        {
            return Err(untrusted());
        }
        self.record
            .trusted(request, Some(approval))
            .ok_or_else(untrusted)
    }

    #[implements("FR-130-AC-3", "FR-064-AC-6")]
    fn grant(
        &self,
        binding: &ContributionBinding,
        command: &[String],
        operation: &Operation,
    ) -> Result<OperationGrant> {
        self.confirm()?;
        self.record
            .grants
            .iter()
            .map(|item| &item.binding)
            .find(|item| {
                super::invariants::grants(
                    binding.scope.state_root(),
                    self.record.root.as_path(),
                    (binding.contribution.kind == ContributionKind::Command)
                        .then_some(binding.contribution.name.as_str()),
                    command,
                    (
                        binding.scope.project_root(),
                        &binding.module,
                        &binding.receipt,
                        &binding.activation,
                        command,
                        operation,
                    ),
                    (
                        item.project.as_deref(),
                        &item.module,
                        &item.receipt,
                        &item.activation,
                        item.command.as_slice(),
                        &item.operation,
                    ),
                )
            })
            .map(|item| OperationGrant {
                operation: item.operation.clone(),
                audience: item.audience.clone(),
                secret: item
                    .secret
                    .as_ref()
                    .map(|name| format!("{}.{name}", item.module.storage_namespace())),
            })
            .ok_or_else(ungranted)
    }
}

fn lock_missing() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::StateInvalid,
        "The lock file of the module authority record is missing.",
    )
    .with_cause(LifecycleCause::AuthorityLockMissing)
}

fn untrusted() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::TrustDenied,
        "The operator has not trusted this exact artifact.",
    )
}

/// The refusal for an operation without a matching current grant.
pub(super) fn ungranted() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::CapabilityDenied,
        "The operation has no matching grant.",
    )
}

#[cfg(all(test, unix))]
#[expect(clippy::unwrap_used, reason = "test failures need the source error")]
#[expect(clippy::indexing_slicing, reason = "the test edits its own record")]
mod tests {
    use std::fs;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use ix_trace_rs::trace;
    use serde_json::json;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(20);

    #[trace("FR-060-AC-3", "FR-060-AC-4", "FR-214-AC-11")]
    #[test]
    fn authority_registration_wire_rejects_null_and_repeated_ids() {
        let temporary = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(temporary.path()).unwrap();
        let authority = AuthorityStore::new(&scope);
        let identity = artifact("reader");
        let origin = ArtifactOrigin::Link {
            directory: temporary.path().to_owned(),
        };
        authority
            .trust(&[ArtifactRequest {
                scope: &scope,
                identity: &identity,
                origin: &origin,
            }])
            .unwrap();
        let file = authority.record();
        let legacy = fs::read(&file).unwrap();
        let mut version_one: serde_json::Value = serde_json::from_slice(&legacy).unwrap();
        version_one["registrations"] = serde_json::Value::Null;
        fs::write(&file, serde_json::to_vec(&version_one).unwrap()).unwrap();
        assert_eq!(
            authority.load().unwrap_err().code(),
            LifecycleCode::StateInvalid
        );

        let approval = json!({
            "registration": vec![0; 32],
            "party": "community",
            "review": null,
            "assignments": [],
        });
        let duplicate = format!(r#"{{"1":{approval},"1":{approval}}}"#);
        let mut deserializer = serde_json::Deserializer::from_str(&duplicate);
        let error = registered_decisions(&mut deserializer).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("duplicate catalog approval trust ID")
        );
        fs::write(&file, legacy).unwrap();
        assert!(
            !super::super::window::rollback_guard(scope.state_root())
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(feature = "catalog-writer-draft")]
    #[trace("FR-060-AC-6", "FR-214-AC-11")]
    #[test]
    fn draft_trust_binds_exact_provenance_and_blocks_v1_rollback_even_after_revocation() {
        let temporary = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(temporary.path()).unwrap();
        let authority = AuthorityStore::new(&scope);
        let mut identity = artifact("reader");
        identity.source = CatalogSourceId::try_new("fixture").unwrap();
        let request = ArtifactRequest {
            scope: &scope,
            identity: &identity,
            origin: &ArtifactOrigin::Catalog,
        };
        let approved = RegisteredApproval {
            registration: [1; 32],
            party: crate::ModuleOrigin::Community,
            review: None,
            assignments: Vec::new(),
        };
        let renamed = RegisteredApproval {
            registration: [2; 32],
            ..approved.clone()
        };
        let id = authority
            .change(|record| record.remember(request, Some(approved.clone())))
            .unwrap();
        {
            let reader = authority.read().unwrap();
            assert_eq!(
                reader.registered_authorization(request, &approved).unwrap(),
                id
            );
            assert_eq!(
                reader
                    .registered_authorization(request, &renamed)
                    .unwrap_err()
                    .code(),
                LifecycleCode::TrustDenied
            );
            assert_eq!(
                reader.authorization(request).unwrap_err().code(),
                LifecycleCode::TrustDenied
            );
        }
        let file = authority.record();
        let before = fs::read(&file).unwrap();
        assert_eq!(
            super::super::window::rollback_guard(scope.state_root())
                .unwrap_err()
                .code(),
            LifecycleCode::RollbackIncompatible
        );
        assert_eq!(fs::read(&file).unwrap(), before);
        authority
            .revoke(&Revocation::Artifact(identity.digest))
            .unwrap();
        assert!(authority.listing().unwrap().is_empty());
        let record = authority.load().unwrap();
        assert!(record.requires_new_reader());
        assert!(record.registrations.unwrap().is_empty());
        assert_eq!(
            super::super::window::rollback_guard(scope.state_root())
                .unwrap_err()
                .code(),
            LifecycleCode::RollbackIncompatible
        );
    }

    fn artifact(name: &str) -> ArtifactIdentity {
        serde_json::from_value(json!({
            "source": "local-link", "module": format!("fixture/{name}"), "version": "1.0.0",
            "platform": "linux/x86_64", "digest": format!("sha256:{}", "a".repeat(64)),
        }))
        .unwrap()
    }

    #[trace("FR-130-AC-5", "FR-130-AC-8")]
    #[test]
    fn repair_and_later_changes_wait_for_a_change_that_loses_its_lock() {
        let temporary = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(temporary.path()).unwrap();
        let store = AuthorityStore::new(&scope);
        let tool = artifact("tool");
        let origin = ArtifactOrigin::Link {
            directory: temporary.path().to_owned(),
        };
        let request = ArtifactRequest {
            scope: &scope,
            identity: &tool,
            origin: &origin,
        };
        let refused = || {
            let lease = store.read().unwrap();
            lease.authorization(request).unwrap_err().code()
        };
        let selection = Revocation::Publisher(PublisherId::try_new("fixture").unwrap());
        let unrelated = |record: &mut AuthorityRecord| {
            let id = TrustId(record.issue()?);
            record.trust.push(TrustDecision {
                id,
                project: Some(temporary.path().join("project")),
                artifact: artifact("other"),
                origin: origin.clone(),
            });
            Ok(id)
        };

        // The interrupted change is the revocation, then one that precedes it.
        for revokes in [true, false] {
            store.trust(&[request]).unwrap();
            thread::scope(|threads| {
                let (done, result) = mpsc::channel();
                store
                    .change(|record| {
                        fs::remove_file(store.lock()).unwrap();
                        let (store, selection) = (&store, &selection);
                        threads.spawn(move || {
                            let restored = store.repair();
                            done.send(()).unwrap();
                            assert!(restored.unwrap());
                            if !revokes {
                                assert_ne!(store.revoke(selection).unwrap().trust, []);
                            }
                        });
                        let waiting = result.recv_timeout(Duration::from_millis(200));
                        assert_eq!(waiting, Err(mpsc::RecvTimeoutError::Timeout));
                        assert!(!store.lock().exists());
                        if revokes {
                            record.trust.clear();
                        } else {
                            unrelated(record)?;
                        }
                        Ok(())
                    })
                    .unwrap();
                result.recv_timeout(LIMIT).unwrap();
            });
            assert_eq!(refused(), LifecycleCode::TrustDenied, "{revokes}");
            assert!(store.listing().unwrap().trust.is_empty(), "{revokes}");
        }
    }
}
