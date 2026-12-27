// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cross-process scope enrollment, immutable generations and durable reference recovery.

mod cleanup;
pub(super) use cleanup::stage_owner;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

use super::artifact::{ArtifactLimits, Stage, hash_key, mismatch, seal_tree, sync_dir};
use super::events::{ScopePhase, scope};
use super::invariants::{ObservedReference, observed_reference};
use super::model::{
    Activation, ArtifactOrigin, CommitPhase, FailurePoint, GenerationId, LifecycleCode,
    LifecycleControl, LifecycleError, Publication, Receipt, ReceiptId, Result, TrustId, invalid,
    storage,
};
use crate::{ArtifactDigest, InstallScope};

const FORMAT: u8 = 1;
const CATALOG_GENERATION_FORMAT: u8 = 2;
pub(crate) const GENERATION_FORMAT: u8 = if super::window::CATALOG_WRITER {
    CATALOG_GENERATION_FORMAT
} else {
    FORMAT
};
const RECORD_LIMIT: u64 = 16 * 1024 * 1024;
const ROOT_LOCK: &str = "root.lock";
const PUBLICATION_LOCK: &str = "publication.lock";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ScopeRecord {
    root: PathBuf,
    project: Option<PathBuf>,
}

pub(super) fn scope_key(scope: &InstallScope) -> Result<[u8; 32]> {
    let bytes = serde_json::to_vec(&ScopeRecord::from(scope)).map_err(|_| invalid())?;
    Ok(hash_key(&bytes))
}

impl From<&InstallScope> for ScopeRecord {
    fn from(scope: &InstallScope) -> Self {
        Self {
            root: scope.state_root().to_owned(),
            project: scope.project_root().map(Path::to_owned),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    version: u8,
    scope: ScopeRecord,
    pub(super) id: GenerationId,
    pub(super) receipts: Vec<Receipt>,
    pub(super) active: Vec<Activation>,
}

impl Snapshot {
    fn empty(scope: &InstallScope) -> Self {
        Self {
            version: FORMAT,
            scope: scope.into(),
            id: GenerationId(0),
            receipts: Vec::new(),
            active: Vec::new(),
        }
    }

    pub(super) fn receipt(&self, id: ReceiptId) -> Option<&Receipt> {
        self.receipts.iter().find(|receipt| receipt.id == id)
    }

    pub(super) fn requires_new_reader(&self) -> bool {
        self.version == CATALOG_GENERATION_FORMAT
    }

    /// Whether the pinned reader, or this build, cannot enforce the generation.
    fn outside_window(&self, switching: bool) -> bool {
        (self.requires_new_reader() && (switching || !super::window::CATALOG_WRITER))
            || self.receipts.iter().any(|receipt| {
                (self.version == FORMAT && receipt.enriched) || receipt.require_evidence().is_err()
            })
    }

    /// Mark creation of a new catalog receipt before its install or activation commits.
    pub(super) fn mark_catalog_write(&mut self) {
        self.version = CATALOG_GENERATION_FORMAT;
    }

    fn validate_generation(&self, scope: &InstallScope, id: GenerationId) -> Result<()> {
        if !matches!(self.version, FORMAT | CATALOG_GENERATION_FORMAT)
            || self.id != id
            || self.scope != ScopeRecord::from(scope)
            || (id.0 == 0
                && (self.version != FORMAT || !self.receipts.is_empty() || !self.active.is_empty()))
            || (self.requires_new_reader()
                && self.receipts.iter().any(|receipt| {
                    receipt.enriched != matches!(receipt.origin, ArtifactOrigin::Catalog)
                }))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    version: u8,
    scope: ScopeRecord,
    predecessor: GenerationId,
    successor: GenerationId,
    phase: CommitPhase,
    receipts: Vec<ReceiptId>,
}

impl Intent {
    fn observed(&self, scope: &InstallScope, current: GenerationId) -> Result<ObservedReference> {
        observed_reference(
            (self.version, &self.scope),
            (FORMAT, &ScopeRecord::from(scope)),
            self.predecessor,
            self.successor,
            current,
        )
        .ok_or_else(invalid)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    version: u8,
    id: GenerationId,
}

/// Direct evidence for one retained generation, read from the validated bytes.
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct RetainedGeneration {
    path: PathBuf,
    current: GenerationId,
    serial: GenerationId,
    contents: Vec<u8>,
}

pub(super) struct Store {
    root: PathBuf,
    directory: PathBuf,
    enrollment: PathBuf,
    scope: InstallScope,
}

/// Directory that holds every lifecycle record of one state root.
pub(super) fn lifecycle_directory(state_root: &Path) -> PathBuf {
    state_root.join("module-lifecycle").join("v1")
}

/// Holds the guard that every publication and authority change under `root` needs.
pub(super) fn root_guard(root: &Path) -> Result<File> {
    exclusive(&root.join(ROOT_LOCK))
}

/// Runs `change` while no scope under `root` publishes or starts an operation.
pub(super) fn quiesced<T>(root: &Path, change: impl FnOnce() -> Result<T>) -> Result<T> {
    let _root = root_guard(root)?;
    let mut gates = Vec::new();
    for scope in children(&root.join("scopes"))? {
        let gate = scope.join(PUBLICATION_LOCK);
        if gate.try_exists().map_err(|_| storage())? {
            gates.push(exclusive(&gate)?);
        }
    }
    let result = change()?;
    drop(gates);
    Ok(result)
}

/// Highest trust authorization that any retained generation under `root` references.
pub(super) fn highest_trust(root: &Path) -> Result<TrustId> {
    let mut highest = TrustId(0);
    for scope in children(&root.join("scopes"))? {
        for path in children(&scope.join("generations"))? {
            // Other names are temporary files that no reference selects.
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let snapshot: Snapshot = read(&path)?.ok_or_else(invalid)?;
            let installed = snapshot.receipts.iter().map(|item| item.verification);
            let activated = snapshot
                .active
                .iter()
                .flat_map(|item| item.trust.iter().map(|(_, trust)| *trust));
            highest = installed.chain(activated).fold(highest, Ord::max);
        }
    }
    Ok(highest)
}

impl Store {
    pub(super) fn new(scope: InstallScope) -> Result<Self> {
        Self::new_at(lifecycle_directory(scope.state_root()), scope)
    }

    fn new_at(root: PathBuf, scope: InstallScope) -> Result<Self> {
        let key = hex::encode(scope_key(&scope)?);
        let directory = root.join("scopes").join(&key);
        let enrollment = root.join("enrolled").join(key);
        Ok(Self {
            root,
            directory,
            enrollment,
            scope,
        })
    }

    pub(super) fn scope(&self) -> &InstallScope {
        &self.scope
    }

    pub(super) fn stage_directory(&self) -> Result<PathBuf> {
        self.checked_root()?;
        let staging = self.root.join("staging");
        ensure_dir(&staging)?;
        Ok(staging)
    }

    fn marker(&self) -> PathBuf {
        self.directory.join("intent.json")
    }

    fn pointer(&self) -> PathBuf {
        self.directory.join("current.json")
    }

    fn serial(&self) -> PathBuf {
        self.directory.join("serial.json")
    }

    fn generation_path(&self, id: GenerationId) -> PathBuf {
        self.directory
            .join("generations")
            .join(format!("{id}.json"))
    }

    #[implements("FR-063-AC-10")]
    pub(super) fn initialize(&self, control: &dyn LifecycleControl) -> Result<()> {
        self.checked_root()?;
        let generations = self.directory.join("generations");
        let enrolled = self.enrollment.parent().ok_or_else(storage)?;
        let content = self.root.join("content");
        let pins = self.root.join("pins");
        for directory in [generations.as_path(), enrolled, &content, &pins] {
            ensure_dir(directory)?;
        }
        control
            .checkpoint(FailurePoint::DirectorySync)
            .map_err(|_| storage())?;
        // A visible directory may come from a writer that stopped before syncing its entry.
        for parent in generations.ancestors().skip(1) {
            sync_dir(parent)?;
            if parent == self.scope.state_root() {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn root_guard(&self) -> Result<File> {
        root_guard(&self.root)
    }

    pub(super) fn writer(&self) -> Result<File> {
        exclusive(&self.directory.join("writer.lock"))
    }

    pub(super) fn read_guard(&self) -> Result<Option<File>> {
        self.checked_root()?;
        let path = self.directory.join(PUBLICATION_LOCK);
        match open_read(&path) {
            Ok(lock) => {
                lock.lock_shared().map_err(|_| storage())?;
                Ok(Some(lock))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                for state in [&self.enrollment, &self.pointer(), &self.marker()] {
                    if state.try_exists().map_err(|_| storage())? {
                        let lock = open_read(&path).map_err(|_| invalid())?;
                        lock.lock_shared().map_err(|_| storage())?;
                        return Ok(Some(lock));
                    }
                }
                Ok(None)
            }
            Err(_) => Err(storage()),
        }
    }

    /// A replacement at the same name does not exclude the writer that owns it.
    pub(super) fn confirm_reader(&self, guard: &File) -> Result<()> {
        if !is_current(guard, &self.directory.join(PUBLICATION_LOCK))? {
            return Err(invalid());
        }
        Ok(())
    }

    fn publication_guard(&self) -> Result<File> {
        exclusive(&self.directory.join(PUBLICATION_LOCK))
    }

    fn check_enrollment(&self) -> Result<bool> {
        let Some(record): Option<ScopeRecord> = read(&self.enrollment)? else {
            return Ok(false);
        };
        if record != ScopeRecord::from(&self.scope) {
            return Err(invalid());
        }
        Ok(true)
    }

    fn authoritative(&self) -> Result<Option<GenerationId>> {
        read::<Pointer>(&self.pointer())?
            .map(|pointer| {
                if pointer.version == FORMAT {
                    Ok(pointer.id)
                } else {
                    Err(invalid())
                }
            })
            .transpose()
    }

    fn generation(&self, id: GenerationId) -> Result<Snapshot> {
        let snapshot: Snapshot = read(&self.generation_path(id))?.ok_or_else(invalid)?;
        snapshot.validate_generation(&self.scope, id)?;
        if snapshot.requires_new_reader() && !super::window::CATALOG_WRITER {
            return Err(super::window::refusal());
        }
        Ok(snapshot)
    }

    #[implements("FR-060-AC-4", "FR-060-AC-9", "FR-063-AC-5", "FR-119-AC-3")]
    pub(super) fn snapshot(&self, gate_exists: bool) -> Result<Snapshot> {
        if !gate_exists {
            return Ok(Snapshot::empty(&self.scope));
        }
        if self.marker().try_exists().map_err(|_| storage())? {
            return Err(uncertain());
        }
        let enrollment = self.check_enrollment()?;
        match self.authoritative()? {
            Some(id) if enrollment || id.0 == 0 => self.generation(id),
            None if !enrollment => Ok(Snapshot::empty(&self.scope)),
            _ => Err(invalid()),
        }
    }

    #[implements("FR-063-AC-5", "FR-063-AC-10")]
    pub(super) fn enroll(&self, control: &dyn LifecycleControl) -> Result<()> {
        let _gate = self.publication_guard()?;
        let snapshot = self.snapshot(true)?;
        let enrolled = self.check_enrollment()?;
        if snapshot.id == GenerationId(0) {
            if self.authoritative()?.is_none() {
                if self
                    .generation_path(snapshot.id)
                    .try_exists()
                    .map_err(|_| storage())?
                {
                    self.generation(snapshot.id)?;
                } else {
                    self.write_generation(&snapshot)?;
                }
                confirm_path(&self.generation_path(snapshot.id))?;
                replace(
                    &self.pointer(),
                    &Pointer {
                        version: FORMAT,
                        id: snapshot.id,
                    },
                )?;
            }
            control
                .checkpoint(FailurePoint::GenesisReferenceSync)
                .map_err(|_| storage())?;
            confirm_path(&self.pointer())?;
            if !enrolled {
                replace(&self.enrollment, &ScopeRecord::from(&self.scope))?;
            }
            control
                .checkpoint(FailurePoint::EnrollmentSync)
                .map_err(|_| storage())?;
            confirm_path(&self.enrollment)?;
            if !enrolled {
                control.record(scope(
                    scope_key(&self.scope)?,
                    ScopePhase::NeverEnrolled,
                    ScopePhase::Settled(snapshot.id),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn allocate(&self, current: GenerationId) -> Result<GenerationId> {
        let serial = read::<Pointer>(&self.serial())?.unwrap_or(Pointer {
            version: FORMAT,
            id: GenerationId(0),
        });
        if serial.version != FORMAT || serial.id < current {
            return Err(invalid());
        }
        let id = GenerationId(serial.id.0.checked_add(1).ok_or_else(storage)?);
        write(
            &self.serial(),
            &Pointer {
                version: FORMAT,
                id,
            },
        )?;
        Ok(id)
    }

    fn write_generation(&self, snapshot: &Snapshot) -> Result<()> {
        snapshot.validate_generation(&self.scope, snapshot.id)?;
        if (snapshot.requires_new_reader() && !super::window::CATALOG_WRITER)
            || snapshot.receipts.iter().any(|receipt| {
                receipt.require_evidence().is_err()
                    || (receipt.enriched && !snapshot.requires_new_reader())
                    || (!receipt.enriched
                        && (receipt.registration.is_some()
                            || receipt.review.is_some()
                            || !receipt.assignments.is_empty()))
            })
        {
            return Err(super::window::refusal());
        }
        if snapshot.requires_new_reader() {
            super::engine::validate_snapshot(snapshot, &self.scope)?;
        }
        let path = self.generation_path(snapshot.id);
        if path.try_exists().map_err(|_| storage())? {
            return Err(invalid());
        }
        write(&path, snapshot)
    }

    #[implements("FR-062-AC-2", "FR-063-AC-1", "FR-063-AC-3", "FR-063-AC-9")]
    pub(super) fn commit(
        &self,
        predecessor: GenerationId,
        candidate: &Snapshot,
        publication: Publication,
        authority: Option<&dyn super::model::AuthorityRead>,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        self.write_generation(candidate)?;
        control
            .checkpoint(FailurePoint::Prepared)
            .map_err(|_| storage())?;
        let _gate = self.publication_guard()?;
        if control.cancelled() {
            return Err(LifecycleError::new(
                LifecycleCode::OperationCancelled,
                "Module operation was cancelled.",
            ));
        }
        let intent = Intent {
            version: FORMAT,
            scope: ScopeRecord::from(&self.scope),
            predecessor,
            successor: candidate.id,
            phase: publication.phase,
            receipts: publication.receipts.clone(),
        };
        let key = scope_key(&self.scope)?;
        // After a displaced lock, the original reader can no longer order this
        // publication against revocation. Removal requires no execution trust.
        if let Some(lease) = authority {
            lease.confirm_current()?;
        }
        write(&self.marker(), &intent).map_err(|_| uncertain())?;
        let publishing = ScopePhase::Publishing(candidate.id);
        control.record(scope(key, ScopePhase::Settled(predecessor), publishing));
        let result = replace(
            &self.pointer(),
            &Pointer {
                version: FORMAT,
                id: candidate.id,
            },
        )
        .map_err(|_| uncertain())
        .and_then(|()| self.confirm(control))
        .and_then(|()| self.retire(control, &publication, true));
        match &result {
            Ok(()) => control.record(scope(key, publishing, ScopePhase::Settled(candidate.id))),
            Err(error)
                if error.code() == LifecycleCode::RetirementUnconfirmed
                    && matches!(self.marker().try_exists(), Ok(false)) =>
            {
                control.record(scope(
                    key,
                    publishing,
                    ScopePhase::RetirementPending(candidate.id),
                ));
            }
            Err(_) => control.record(scope(key, publishing, ScopePhase::Uncertain)),
        }
        result?;
        Ok(publication)
    }

    fn confirm(&self, control: &dyn LifecycleControl) -> Result<()> {
        control
            .checkpoint(FailurePoint::ReferenceSync)
            .map_err(|_| uncertain())?;
        open_read(&self.pointer())
            .and_then(|file| file.sync_all())
            .map_err(|_| uncertain())?;
        sync_dir(&self.directory).map_err(|_| uncertain())
    }

    fn retire(
        &self,
        control: &dyn LifecycleControl,
        committed: &Publication,
        visible: bool,
    ) -> Result<()> {
        let failure = || {
            LifecycleError::new(
                LifecycleCode::RetirementUnconfirmed,
                "The generation is durable but intent retirement is unconfirmed.",
            )
            .after(committed.clone())
        };
        if visible {
            control
                .checkpoint(FailurePoint::RetireRemove)
                .map_err(|_| failure())?;
            fs::remove_file(self.marker()).map_err(|_| failure())?;
        }
        control
            .checkpoint(FailurePoint::RetireSync)
            .map_err(|_| failure())?;
        sync_dir(&self.directory).map_err(|_| failure())
    }

    #[implements("FR-063-AC-3", "FR-063-AC-8", "FR-063-AC-9")]
    pub(super) fn repair(
        &self,
        control: &dyn LifecycleControl,
        validate: impl FnOnce(&Snapshot) -> Result<()>,
    ) -> Result<Publication> {
        let empty = Publication {
            generation: GenerationId(0),
            phase: CommitPhase::Unchanged,
            receipts: Vec::new(),
        };
        self.checked_root()?;
        if !self.enrollment.try_exists().map_err(|_| storage())?
            && !self.pointer().try_exists().map_err(|_| storage())?
            && !self.marker().try_exists().map_err(|_| storage())?
        {
            return Ok(empty);
        }
        let _root = self.root_guard()?;
        if !self.check_enrollment()? {
            if self.marker().try_exists().map_err(|_| storage())? {
                return Err(invalid());
            }
            return match self.authoritative()? {
                None => Ok(empty),
                Some(id) if id.0 == 0 => {
                    validate(&self.generation(id)?)?;
                    Ok(empty)
                }
                Some(_) => Err(invalid()),
            };
        }
        let _writer = self.writer()?;
        let _gate = self.publication_guard()?;
        let id = self.authoritative()?.ok_or_else(invalid)?;
        let intent: Option<Intent> = read(&self.marker())?;
        let reference = intent
            .as_ref()
            .map(|marker| marker.observed(&self.scope, id))
            .transpose()?;
        validate(&self.generation(id)?)?;
        let committed = intent
            .as_ref()
            .filter(|_| reference == Some(ObservedReference::Successor))
            .map_or_else(
                || Publication {
                    generation: id,
                    phase: CommitPhase::Unchanged,
                    receipts: Vec::new(),
                },
                |marker| Publication {
                    generation: id,
                    phase: marker.phase,
                    receipts: marker.receipts.clone(),
                },
            );
        if intent.is_some() {
            self.confirm(control)?;
        }
        let previous = if intent.is_some() {
            ScopePhase::Uncertain
        } else {
            ScopePhase::Observed(id)
        };
        let key = scope_key(&self.scope)?;
        self.retire(control, &committed, intent.is_some())?;
        control.record(scope(key, previous, ScopePhase::Settled(id)));
        Ok(Publication {
            phase: CommitPhase::Repaired,
            ..committed
        })
    }

    pub(super) fn related(&self) -> Result<Vec<Self>> {
        if self.scope.project_root().is_some() {
            let user =
                InstallScope::from_stored(self.scope.state_root(), None).ok_or_else(invalid)?;
            return Ok(vec![Self::new_at(self.root.clone(), user)?]);
        }
        Ok(self
            .enrolled()?
            .into_iter()
            .filter(|store| store.scope != self.scope)
            .collect())
    }

    fn enrolled(&self) -> Result<Vec<Self>> {
        let mut scopes = Vec::new();
        for path in children(self.enrollment.parent().ok_or_else(storage)?)? {
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".tmp"))
            {
                continue;
            }
            let record: ScopeRecord = read(&path)?.ok_or_else(invalid)?;
            if record.root != self.scope.state_root() {
                return Err(invalid());
            }
            let scope = InstallScope::from_stored(&record.root, record.project.as_deref())
                .ok_or_else(invalid)?;
            let store = Self::new_at(self.root.clone(), scope)?;
            if store.enrollment != path {
                return Err(invalid());
            }
            scopes.push(store);
        }
        for directory in children(&self.root.join("scopes"))? {
            if scopes.iter().any(|store| store.directory == directory) {
                continue;
            }
            let intent = directory.join("intent.json");
            let pointer: Option<Pointer> = read(&directory.join("current.json"))?;
            if intent.try_exists().map_err(|_| storage())?
                || children(&directory.join("generations"))?
                    .iter()
                    .any(|path| {
                        path.extension().is_some_and(|ext| ext == "json")
                            && path.file_name().is_none_or(|name| name != "0.json")
                    })
                || pointer.is_some_and(|pointer| pointer.version != FORMAT || pointer.id.0 != 0)
            {
                return Err(invalid());
            }
        }
        scopes.sort_unstable_by(|left, right| left.directory.cmp(&right.directory));
        Ok(scopes)
    }

    /// Inspect every retained generation without repairing, pinning or publishing it.
    #[implements("FR-060-AC-4", "FR-060-AC-7", "FR-060-AC-8", "FR-214-AC-11")]
    pub(super) fn window(
        &self,
        switching: bool,
        authority: Option<&super::authority::AuthorityRecord>,
        validate_manifest: fn(&Receipt, &InstallScope) -> Result<()>,
    ) -> Result<Vec<RetainedGeneration>> {
        self.checked_root()?;
        let mut evidence = Vec::new();
        let mut incompatible = false;
        for store in self.enrolled()? {
            let current = store.authoritative()?.ok_or_else(invalid)?;
            if let Some(marker) = read::<Intent>(&store.marker())? {
                marker.observed(&store.scope, current)?;
                if switching {
                    return Err(uncertain());
                }
            }
            let serial = read::<Pointer>(&store.serial())?.unwrap_or(Pointer {
                version: FORMAT,
                id: GenerationId(0),
            });
            if serial.version != FORMAT || serial.id < current {
                return Err(invalid());
            }
            let mut found = false;
            for path in children(&store.directory.join("generations"))? {
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let (snapshot, contents) = read_record::<Snapshot>(&path)?.ok_or_else(invalid)?;
                snapshot.validate_generation(&store.scope, snapshot.id)?;
                if path != store.generation_path(snapshot.id) || snapshot.id > serial.id {
                    return Err(invalid());
                }
                super::engine::validate_snapshot(&snapshot, &store.scope)?;
                for receipt in &snapshot.receipts {
                    validate_manifest(receipt, &store.scope)?;
                }
                if let Some(authority) = authority {
                    authority.validate_generation(&snapshot, &store.scope, switching)?;
                }
                found |= snapshot.id == current;
                incompatible |= snapshot.outside_window(switching);
                if switching {
                    evidence.push(RetainedGeneration {
                        path,
                        current,
                        serial: serial.id,
                        contents,
                    });
                }
            }
            if !found {
                return Err(invalid());
            }
        }
        if incompatible {
            return Err(super::window::refusal());
        }
        evidence.sort_unstable();
        Ok(evidence)
    }

    /// Refuse a valid generation outside the window that damaged state would hide.
    ///
    /// This reads each generation in its own right. It does not depend on an
    /// enrollment, a pointer or another generation, and skips an invalid one.
    #[implements("FR-060-AC-9")]
    pub(super) fn refuse_hidden_incompatibility(
        &self,
        validate_manifest: fn(&Receipt, &InstallScope) -> Result<()>,
    ) -> Result<()> {
        for directory in children(&self.root.join("scopes"))? {
            for path in children(&directory.join("generations"))? {
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                match self.stored_generation(&path, validate_manifest) {
                    Ok(snapshot) if snapshot.outside_window(false) => {
                        return Err(super::window::refusal());
                    }
                    Err(error) if error.code() != LifecycleCode::StateInvalid => return Err(error),
                    Ok(_) | Err(_) => {}
                }
            }
        }
        Ok(())
    }

    /// Read the generation at `path` and validate it for the scope that it names.
    fn stored_generation(
        &self,
        path: &Path,
        validate_manifest: fn(&Receipt, &InstallScope) -> Result<()>,
    ) -> Result<Snapshot> {
        let snapshot: Snapshot = read(path)?.ok_or_else(invalid)?;
        let recorded = &snapshot.scope;
        if recorded.root != self.scope.state_root() {
            return Err(invalid());
        }
        let scope = InstallScope::from_stored(&recorded.root, recorded.project.as_deref())
            .ok_or_else(invalid)?;
        let store = Self::new_at(self.root.clone(), scope)?;
        if store.generation_path(snapshot.id) != path {
            return Err(invalid());
        }
        snapshot.validate_generation(&store.scope, snapshot.id)?;
        super::engine::validate_snapshot(&snapshot, &store.scope)?;
        for receipt in &snapshot.receipts {
            validate_manifest(receipt, &store.scope)?;
        }
        Ok(snapshot)
    }

    #[implements("FR-063-AC-11", "FR-063-AC-5")]
    fn checked_root(&self) -> Result<()> {
        let mut path = self.root.as_path();
        while path != self.scope.state_root() {
            match path.symlink_metadata() {
                Ok(metadata) if !metadata.is_dir() => return Err(storage()),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(storage()),
            }
            path = path.parent().ok_or_else(storage)?;
        }
        cleanup::check_directory(self.scope.state_root())?;
        for name in ["staging", "content", "pins", "enrolled", "scopes"] {
            cleanup::check_directory(&self.root.join(name))?;
        }
        cleanup::check_directory(&self.directory)?;
        cleanup::check_directory(&self.directory.join("generations"))
    }

    #[implements("FR-063-AC-6", "FR-063-AC-7", "FR-063-AC-11")]
    pub(super) fn reclaim(
        &self,
        validate: impl Fn(&Snapshot, &InstallScope) -> Result<()>,
    ) -> Result<()> {
        self.checked_root()?;
        if !self.root.try_exists().map_err(|_| storage())? {
            return Ok(());
        }
        let _root = self.root_guard()?;
        self.checked_root()?;
        let staging = self.root.join("staging");
        for path in children(&staging)? {
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("candidate-"))
            {
                cleanup::abandoned(&path)?;
            }
        }
        if !self
            .enrollment
            .parent()
            .ok_or_else(storage)?
            .try_exists()
            .map_err(|_| storage())?
        {
            return Ok(());
        }
        let mut reachable = std::collections::BTreeSet::new();
        let scopes = self.enrolled()?;
        let writers = scopes
            .iter()
            .map(Self::writer)
            .collect::<Result<Vec<_>>>()?;
        for store in scopes {
            let gate = store.read_guard()?;
            let snapshot: Snapshot = store.snapshot(gate.is_some())?;
            validate(&snapshot, store.scope())?;
            reachable.extend(snapshot.receipts.into_iter().map(|receipt| {
                receipt
                    .seal
                    .as_str()
                    .trim_start_matches("sha256:")
                    .to_owned()
            }));
        }
        let content = self.root.join("content");
        for path in children(&content)? {
            let Some(key) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            cleanup::retired(
                &path,
                &self.root.join("pins").join(key),
                reachable.contains(key),
            )?;
        }
        drop(writers);
        Ok(())
    }

    fn content(&self, seal: &ArtifactDigest) -> PathBuf {
        self.root
            .join("content")
            .join(seal.as_str().trim_start_matches("sha256:"))
    }

    #[implements("FR-063-AC-10")]
    pub(super) fn promote(
        &self,
        stage: &Stage,
        limits: ArtifactLimits,
        control: &dyn LifecycleControl,
    ) -> Result<()> {
        let target = self.content(&stage.seal);
        let pin = self.pin_path(&stage.seal);
        let pin_guard = open_lock(&pin)?;
        pin_guard.sync_all().map_err(|_| storage())?;
        sync_dir(pin.parent().ok_or_else(storage)?)?;
        if target.try_exists().map_err(|_| storage())? {
            if self.verify(&stage.seal, limits).is_ok() {
                return self.confirm_content(&stage.seal, control);
            }
            pin_guard.try_lock().map_err(|_| mismatch())?;
            let tree = open_tree(&target)?;
            tree.try_lock().map_err(|_| mismatch())?;
            if !is_current(&tree, &target)? {
                return Err(mismatch());
            }
            fs::rename(&target, stage.directory.path().join("damaged")).map_err(|_| storage())?;
        }
        if seal_tree(&stage.content(), limits)? != stage.seal {
            return Err(mismatch());
        }
        fs::rename(stage.content(), &target).map_err(|_| storage())?;
        sync_dir(stage.directory.path())?;
        self.confirm_content(&stage.seal, control)
    }

    pub(super) fn confirm_content(
        &self,
        seal: &ArtifactDigest,
        control: &dyn LifecycleControl,
    ) -> Result<()> {
        control
            .checkpoint(FailurePoint::ContentSync)
            .map_err(|_| storage())?;
        sync_dir(self.content(seal).parent().ok_or_else(storage)?)
    }

    pub(super) fn verify(&self, seal: &ArtifactDigest, limits: ArtifactLimits) -> Result<PathBuf> {
        let content = self.content(seal);
        if seal_tree(&content, limits).map_err(|_| mismatch())? != *seal {
            return Err(mismatch());
        }
        Ok(content)
    }

    pub(super) fn pin(
        &self,
        seal: &ArtifactDigest,
        limits: ArtifactLimits,
    ) -> Result<(ContentGuard, PathBuf)> {
        let pin = open_read(&self.pin_path(seal)).map_err(|_| mismatch())?;
        pin.lock_shared().map_err(|_| storage())?;
        let path = self.content(seal);
        let tree = open_tree(&path).map_err(|_| mismatch())?;
        tree.lock_shared().map_err(|_| storage())?;
        self.verify(seal, limits)?;
        if !is_current(&tree, &path)? || !is_current(&pin, &self.pin_path(seal))? {
            return Err(mismatch());
        }
        Ok((
            ContentGuard {
                _pin: pin,
                _tree: tree,
            },
            path,
        ))
    }

    fn pin_path(&self, seal: &ArtifactDigest) -> PathBuf {
        self.root
            .join("pins")
            .join(seal.as_str().trim_start_matches("sha256:"))
    }
}

/// The tree itself remains locked even if the named pin is displaced.
pub(super) struct ContentGuard {
    _pin: File,
    _tree: File,
}

#[cfg(unix)]
fn open_tree(path: &Path) -> Result<File> {
    use rustix::fs::{Mode, OFlags, open};

    open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|_| storage())
}

#[cfg(not(unix))]
fn open_tree(_: &Path) -> Result<File> {
    Err(storage())
}

/// Whether only the owner may access a record.
#[cfg(unix)]
#[expect(clippy::verbose_bit_mask, reason = "the mask names permission bits")]
pub(super) fn owner_only(path: &Path) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = path.symlink_metadata().map_err(|_| storage())?;
    Ok(metadata.permissions().mode() & 0o077 == 0)
}

#[cfg(not(unix))]
pub(super) fn owner_only(_path: &Path) -> Result<bool> {
    Err(storage())
}

fn children(directory: &Path) -> Result<Vec<PathBuf>> {
    let reader = match fs::read_dir(directory) {
        Ok(reader) => reader,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(storage()),
    };
    reader
        .map(|entry| entry.map(|entry| entry.path()).map_err(|_| storage()))
        .collect()
}

fn uncertain() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::PublicationUncertain,
        "Module publication requires explicit repair.",
    )
}

pub(super) fn ensure_dir(directory: &Path) -> Result<()> {
    match directory.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = directory.parent().ok_or_else(storage)?;
            ensure_dir(parent)?;
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(directory) {
                Ok(()) => sync_dir(parent),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => ensure_dir(directory),
                Err(_) => Err(storage()),
            }
        }
        Ok(_) | Err(_) => Err(storage()),
    }
}

#[cfg(unix)]
pub(super) fn open_read(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

#[cfg(not(unix))]
pub(super) fn open_read(_path: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether `lock` is still the file that other processes open at `path`.
#[cfg(unix)]
pub(super) fn is_current(lock: &File, path: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = lock.metadata().map_err(|_| storage())?;
    match path.symlink_metadata() {
        Ok(current) => Ok((held.dev(), held.ino()) == (current.dev(), current.ino())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(storage()),
    }
}

#[cfg(not(unix))]
pub(super) fn is_current(_lock: &File, _path: &Path) -> Result<bool> {
    Err(storage())
}

/// Creates a missing lock file and makes its directory entry durable.
pub(super) fn create_lock(path: &Path) -> Result<()> {
    open_lock(path)?.sync_all().map_err(|_| storage())?;
    sync_dir(path.parent().ok_or_else(storage)?)
}

fn open_lock(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(
            i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).map_err(|_| storage())?,
        );
    }
    let file = options.open(path).map_err(|_| storage())?;
    if !file.metadata().map_err(|_| storage())?.is_file() {
        return Err(invalid());
    }
    Ok(file)
}

pub(super) fn exclusive(path: &Path) -> Result<File> {
    let file = open_lock(path)?;
    file.lock().map_err(|_| storage())?;
    Ok(file)
}

pub(super) fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    Ok(read_record(path)?.map(|(record, _)| record))
}

fn read_record<T: DeserializeOwned>(path: &Path) -> Result<Option<(T, Vec<u8>)>> {
    let file = match open_read(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => return Err(invalid()),
        Err(_) => return Err(storage()),
    };
    let mut bytes = Vec::new();
    file.take(RECORD_LIMIT.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| storage())?;
    if u64::try_from(bytes.len()).map_err(|_| invalid())? > RECORD_LIMIT {
        return Err(invalid());
    }
    let record = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    Ok(Some((record, bytes)))
}

fn replace(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| invalid())?;
    if u64::try_from(bytes.len()).map_err(|_| invalid())? > RECORD_LIMIT {
        return Err(storage());
    }
    let parent = path.parent().ok_or_else(storage)?;
    let mut file = NamedTempFile::new_in(parent).map_err(|_| storage())?;
    file.write_all(&bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|_| storage())?;
    file.persist(path).map_err(|_| storage())?;
    Ok(())
}

pub(super) fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    replace(path, value)?;
    sync_dir(path.parent().ok_or_else(storage)?)
}

fn confirm_path(path: &Path) -> Result<()> {
    open_read(path)
        .and_then(|file| file.sync_all())
        .map_err(|_| storage())?;
    sync_dir(path.parent().ok_or_else(storage)?)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test failures need the source error")]
mod tests {
    use ix_module::manifest::ModuleManifest;
    use ix_trace_rs::trace;
    use serde_json::value::to_raw_value;

    use super::*;
    use crate::lifecycle::{Uninterrupted, rollback_guard};
    use crate::{
        ArtifactIdentity, CatalogSourceId, LockedArtifact, ResolutionLock, TargetPlatform,
    };

    /// A receipt of a module that a catalog selected.
    fn catalog_receipt(scope: &InstallScope, id: ReceiptId) -> Receipt {
        let manifest = ModuleManifest::parse(
            r#"
manifest_version = 1
id = "fixture/tool"
version = "1.0.0"
[compatibility]
host = "^1.0"
protocols = [1]
platforms = ["linux/x86_64"]

[[commands]]
root = "tool"

[[commands.routes]]
path = []
help = "Run the tool"
executable = { entrypoint = "bin/run", mode = "structured" }
"#,
        )
        .unwrap();
        let platform = TargetPlatform::try_new("linux/x86_64").unwrap();
        let digest = ArtifactDigest::try_new(&format!("sha256:{}", "1".repeat(64))).unwrap();
        let identity = ArtifactIdentity {
            source: CatalogSourceId::try_new("fixture").unwrap(),
            module: manifest.id.clone(),
            version: manifest.version.clone(),
            platform: platform.clone(),
            digest: digest.clone(),
        };
        let lock = ResolutionLock::from_selection(
            scope,
            &platform,
            vec![identity.module.clone()],
            vec![LockedArtifact {
                artifact: identity.clone(),
                dependencies: Vec::new(),
                contributions: crate::manifest_contributions(&manifest).unwrap(),
            }],
        )
        .unwrap();
        Receipt {
            id,
            enriched: true,
            party: identity.origin(),
            review: None,
            assignments: Vec::new(),
            registration: Some([7; 32]),
            artifact: identity,
            origin: ArtifactOrigin::Catalog,
            verification: TrustId(1),
            seal: digest,
            manifest: to_raw_value(&manifest).unwrap(),
            lock: to_raw_value(&lock).unwrap(),
            dependencies: Vec::new(),
        }
    }

    #[test]
    #[trace("FR-060-AC-4", "FR-060-AC-7", "FR-214-AC-11")]
    fn catalog_receipts_require_the_new_reader_even_after_removal() {
        let root = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(root.path()).unwrap();
        let store = Store::new(scope.clone()).unwrap();
        store.initialize(&Uninterrupted).unwrap();
        store.enroll(&Uninterrupted).unwrap();
        let mut snapshot = store.snapshot(true).unwrap();
        let genesis = snapshot.id;
        assert!(!snapshot.requires_new_reader());

        snapshot.id = store.allocate(genesis).unwrap();
        let receipt = ReceiptId {
            scope: scope_key(&scope).unwrap(),
            generation: snapshot.id,
            index: 0,
        };
        snapshot.receipts.push(catalog_receipt(&scope, receipt));
        assert_eq!(
            store.write_generation(&snapshot).unwrap_err().code(),
            LifecycleCode::RollbackIncompatible
        );
        snapshot.mark_catalog_write();
        if !super::super::window::CATALOG_WRITER {
            assert_eq!(
                store.write_generation(&snapshot).unwrap_err().code(),
                LifecycleCode::RollbackIncompatible
            );
            // A draft generation created by a different binary is readable
            // only when that binary opted into the new reader.
            write(&store.generation_path(snapshot.id), &snapshot).unwrap();
            assert_eq!(
                store.generation(snapshot.id).unwrap_err().code(),
                LifecycleCode::RollbackIncompatible
            );
            return;
        }
        let installed = Publication {
            generation: snapshot.id,
            phase: CommitPhase::Installed,
            receipts: vec![receipt],
        };
        store
            .commit(genesis, &snapshot, installed, None, &Uninterrupted)
            .unwrap();
        let mut retained = store.snapshot(true).unwrap();
        assert!(retained.requires_new_reader());
        assert_eq!(
            retained.receipt(receipt).unwrap().registration,
            Some([7; 32])
        );
        let predecessor = retained.id;
        retained.id = store.allocate(predecessor).unwrap();
        retained.receipts.clear();
        let removed = Publication {
            generation: retained.id,
            phase: CommitPhase::Removed,
            receipts: vec![receipt],
        };
        store
            .commit(predecessor, &retained, removed, None, &Uninterrupted)
            .unwrap();
        let reopened = store.snapshot(true).unwrap();
        assert!(reopened.requires_new_reader());
        assert!(reopened.receipts.is_empty());
        assert_eq!(
            rollback_guard(root.path()).unwrap_err().code(),
            LifecycleCode::RollbackIncompatible
        );
    }
}
