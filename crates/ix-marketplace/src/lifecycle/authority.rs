// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable operator trust decisions and operation grants.
//!
//! A lease holds the shared lock on `authority.lock`. Every change takes it
//! exclusively before any other lifecycle lock.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ix_module::protocol::Operation;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use super::model::{
    ActivationId, ArtifactOrigin, ArtifactRequest, Authority, AuthorityRead, ContributionBinding,
    LifecycleCode, LifecycleError, ReceiptId, Result, TrustId, invalid, storage,
};
use super::store::{
    ensure_dir, exclusive, lifecycle_directory, open_read, owner_only, read, write,
};
use crate::execution::OperationGrant;
use crate::{
    ArtifactDigest, ArtifactIdentity, CatalogSourceId, ContributionKind, ContributionName,
    InstallScope, ModuleId, PublisherId,
};

const FORMAT: u8 = 1;
const MAX_AUDIENCE_BYTES: usize = 2_048;

/// Operator-issued grant serial. A removed serial is never issued again.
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

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AuthorityRecord {
    version: u8,
    root: PathBuf,
    /// Highest trust or grant ID that was ever issued.
    serial: u64,
    trust: Vec<TrustDecision>,
    grants: Vec<GrantDecision>,
}

impl AuthorityRecord {
    fn empty(root: &Path) -> Self {
        Self {
            version: FORMAT,
            root: root.to_owned(),
            serial: 0,
            trust: Vec::new(),
            grants: Vec::new(),
        }
    }

    fn validate(&self, root: &Path) -> Result<()> {
        let mut ids = BTreeSet::new();
        let mut issued = self
            .trust
            .iter()
            .map(|item| item.id.0)
            .chain(self.grants.iter().map(|item| item.id.0));
        if self.version != FORMAT
            || self.root != root
            || !issued.all(|id| id != 0 && id <= self.serial && ids.insert(id))
            || !self.grants.iter().all(|item| valid_binding(&item.binding))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn issue(&mut self) -> Result<u64> {
        self.serial = self.serial.checked_add(1).ok_or_else(invalid)?;
        Ok(self.serial)
    }

    fn trusted(&self, request: ArtifactRequest<'_>) -> Option<TrustId> {
        self.trust
            .iter()
            .find(|item| {
                item.project.as_deref() == request.scope.project_root()
                    && item.artifact == *request.identity
                    && item.origin == *request.origin
            })
            .map(|item| item.id)
    }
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
    #[implements("FR-130-AC-5", "FR-130-AC-6")]
    fn lease(&self) -> Result<AuthorityLease> {
        if !exists(&self.record())? {
            return Ok(AuthorityLease {
                record: AuthorityRecord::empty(&self.root),
                _guard: None,
            });
        }
        let guard = open_read(&self.lock()).map_err(|error| match error.kind() {
            ErrorKind::NotFound | ErrorKind::InvalidData => invalid(),
            _ => storage(),
        })?;
        guard.lock_shared().map_err(|_| storage())?;
        Ok(AuthorityLease {
            record: self.load()?,
            _guard: Some(guard),
        })
    }

    #[implements("FR-130-AC-5", "FR-130-AC-6")]
    fn change<T>(&self, edit: impl FnOnce(&mut AuthorityRecord) -> Result<T>) -> Result<T> {
        ensure_dir(&self.directory)?;
        // A new lock would not exclude a lease that still holds the missing one.
        if exists(&self.record())? && !exists(&self.lock())? {
            return Err(invalid());
        }
        let _guard = exclusive(&self.lock())?;
        let mut record = self.load()?;
        let result = edit(&mut record)?;
        record.validate(&self.root)?;
        write(&self.record(), &record)?;
        Ok(result)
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
        self.change(|record| {
            requests
                .iter()
                .map(|request| {
                    if let Some(id) = record.trusted(*request) {
                        return Ok(id);
                    }
                    let id = TrustId(record.issue()?);
                    record.trust.push(TrustDecision {
                        id,
                        project: request.scope.project_root().map(Path::to_owned),
                        artifact: request.identity.clone(),
                        origin: request.origin.clone(),
                    });
                    Ok(id)
                })
                .collect()
        })
    }

    /// Records an approved grant for one exact command activation.
    ///
    /// # Errors
    /// Returns `capability_denied` for an invalid binding, or a storage failure.
    #[implements("FR-130-AC-3")]
    pub fn grant(&self, binding: GrantBinding) -> Result<GrantId> {
        if !valid_binding(&binding) {
            return Err(LifecycleError::new(
                LifecycleCode::CapabilityDenied,
                "The grant binding is invalid.",
            ));
        }
        self.change(|record| {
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
            Ok(AuthorityListing {
                trust: record
                    .trust
                    .extract_if(.., |item| selection.trust(item))
                    .collect(),
                grants: record
                    .grants
                    .extract_if(.., |item| selection.grant(item))
                    .collect(),
            })
        })
    }
}

fn exists(path: &Path) -> Result<bool> {
    path.try_exists().map_err(|_| storage())
}

struct AuthorityLease {
    record: AuthorityRecord,
    _guard: Option<File>,
}

impl Authority for AuthorityStore {
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>> {
        Ok(Box::new(self.lease()?))
    }
}

impl AuthorityRead for AuthorityLease {
    fn authorization(&self, request: ArtifactRequest<'_>) -> Result<TrustId> {
        if request.scope.state_root() != self.record.root {
            return Err(untrusted());
        }
        self.record.trusted(request).ok_or_else(untrusted)
    }

    #[implements("FR-130-AC-3", "FR-064-AC-6")]
    fn grant(
        &self,
        binding: &ContributionBinding,
        command: &[String],
        operation: &Operation,
    ) -> Result<OperationGrant> {
        self.record
            .grants
            .iter()
            .map(|item| &item.binding)
            .find(|item| {
                binding.scope.state_root() == self.record.root
                    && binding.contribution.kind == ContributionKind::Command
                    && command.first().map(String::as_str)
                        == Some(binding.contribution.name.as_str())
                    && item.project.as_deref() == binding.scope.project_root()
                    && item.module == binding.module
                    && item.receipt == binding.receipt
                    && item.activation == binding.activation
                    && item.command == command
                    && item.operation == *operation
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
