// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Read-only evidence and the publication boundary for native switches.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;

use super::authority::{AuthorityRecord, AuthorityStore};
use super::model::{LifecycleCode, LifecycleError, Result, storage};
use super::store::{RetainedGeneration, Store};
use crate::InstallScope;

pub(crate) const CATALOG_WRITER: bool = cfg!(feature = "catalog-writer-draft");

/// Held from the first compatibility read until the active link is replaced.
#[must_use = "hold publication exclusion through the switch"]
#[derive(Debug)]
pub struct RollbackGuard {
    _gate: Vec<File>,
    root: PathBuf,
    observed: Evidence,
}

#[derive(Debug, Eq, PartialEq)]
struct Evidence {
    root_present: bool,
    #[cfg(unix)]
    root_identity: Option<(u64, u64)>,
    generations: Vec<RetainedGeneration>,
    decisions: BTreeMap<PathBuf, Vec<crate::Withdrawal>>,
    authority: Option<AuthorityRecord>,
}

impl RollbackGuard {
    /// True only when there is no lifecycle, approval or release evidence.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.observed.generations.is_empty()
            && self.observed.authority.is_none()
            && self.observed.decisions.is_empty()
    }

    /// Reject a stale preflight immediately before the active link change.
    ///
    /// # Errors
    /// Returns a lifecycle error for unreadable or changed authority or module state.
    #[implements("FR-214-AC-11")]
    pub fn confirm(&self) -> std::result::Result<(), LifecycleError> {
        if inspect(
            &self.root,
            Mode::Switch,
            super::model::Receipt::validate_native,
        )? != self.observed
        {
            return Err(refusal());
        }
        Ok(())
    }
}

/// Exclude marketplace publication and check every retained user and project generation.
/// No lifecycle directory, enrollment or lock file is created by this inspection.
///
/// # Errors
/// Refuses damaged state or evidence the pinned rollback binary cannot enforce.
#[implements(
    "FR-057-AC-2",
    "FR-214-AC-4",
    "FR-214-AC-5",
    "FR-214-AC-10",
    "FR-214-AC-11"
)]
pub fn rollback_guard(root: &Path) -> std::result::Result<RollbackGuard, LifecycleError> {
    let gate = directory_guard(root, true)?;
    Ok(RollbackGuard {
        _gate: gate,
        root: root.to_owned(),
        observed: inspect(root, Mode::Switch, super::model::Receipt::validate_native)?,
    })
}

fn directory_guard(root: &Path, switch: bool) -> Result<Vec<File>> {
    // Lock the directory inode, independent of an authority file or scope gate
    // that may be absent. Read-only probes do not take a publication lease.
    let mut guards = Vec::new();
    for path in root.ancestors() {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(storage()),
        };
        if !file.metadata().map_err(|_| storage())?.is_dir() {
            return Err(storage());
        }
        if switch {
            file.lock().map_err(|_| storage())?;
        } else {
            file.lock_shared().map_err(|_| storage())?;
        }
        guards.push(file);
        // A writer must also share the gate a switch would acquire if the
        // state root did not exist yet, even after the first mkdir.
        if switch {
            break;
        }
    }
    if guards.is_empty() {
        return Err(storage());
    }
    Ok(guards)
}

#[implements("FR-060-AC-7", "FR-214-AC-11")]
pub(super) fn before_write(root: &Path) -> Result<Vec<File>> {
    let guard = directory_guard(root, false)?;
    check(root)?;
    Ok(guard)
}

pub(super) fn check(root: &Path) -> Result<()> {
    inspect(root, Mode::Write, super::model::Receipt::validate_native).map(drop)
}

#[implements("FR-060-AC-7", "FR-214-AC-11")]
pub(crate) fn catalog_publication(directory: &Path) -> Result<Vec<File>> {
    let root = directory.parent().ok_or_else(storage)?;
    before_write(root)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Write,
    Switch,
    RestoreLock,
}

pub(super) fn before_lock_repair(root: &Path) -> Result<Vec<File>> {
    let guard = directory_guard(root, false)?;
    inspect(
        root,
        Mode::RestoreLock,
        super::model::Receipt::validate_native,
    )?;
    Ok(guard)
}

type ManifestCheck = fn(&super::model::Receipt, &InstallScope) -> Result<()>;

pub(super) fn check_admission<A: super::model::Admission>(root: &Path) -> Result<()> {
    inspect(root, Mode::Write, |receipt, _scope| {
        serde_json::from_str::<A::Manifest>(receipt.manifest.get())
            .map(drop)
            .map_err(|_| super::model::invalid())
    })
    .map(drop)
}

pub(super) fn for_admission<A: super::model::Admission>(root: &Path) -> Result<Vec<File>> {
    let guard = directory_guard(root, false)?;
    check_admission::<A>(root)?;
    Ok(guard)
}

#[implements("FR-133-AC-6")]
fn inspect(root: &Path, mode: Mode, validate_manifest: ManifestCheck) -> Result<Evidence> {
    let switching = mode == Mode::Switch;
    if !root.try_exists().map_err(|_| storage())? {
        return Ok(Evidence {
            root_present: false,
            #[cfg(unix)]
            root_identity: None,
            generations: Vec::new(),
            decisions: BTreeMap::new(),
            authority: None,
        });
    }
    let scope = InstallScope::user(root).map_err(|_| storage())?;
    let authority = AuthorityStore::new(&scope).window(mode != Mode::RestoreLock)?;
    if (switching || !CATALOG_WRITER)
        && authority
            .as_ref()
            .is_some_and(AuthorityRecord::requires_new_reader)
    {
        return Err(refusal());
    }
    let store = Store::new(scope.clone())?;
    let generations = match store.window(switching, authority.as_ref(), validate_manifest) {
        // The restored lock changes no decision, and a damaged scope authorizes
        // nothing with or without it. Damage must not hide an incompatible scope.
        Err(error) if mode == Mode::RestoreLock && error.code() == LifecycleCode::StateInvalid => {
            store.refuse_hidden_incompatibility(validate_manifest)?;
            Vec::new()
        }
        generations => generations?,
    };
    let decisions = crate::withdrawal::decisions(&root.join("marketplace"))
        .map_err(|_| super::model::invalid())?;
    if (switching || !CATALOG_WRITER) && decisions.values().any(|items| !items.is_empty()) {
        return Err(refusal());
    }
    Ok(Evidence {
        root_present: true,
        #[cfg(unix)]
        root_identity: {
            use std::os::unix::fs::MetadataExt;
            let metadata = root.metadata().map_err(|_| storage())?;
            Some((metadata.dev(), metadata.ino()))
        },
        generations,
        decisions,
        authority,
    })
}

pub(super) fn refusal() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::RollbackIncompatible,
        "Module authority cannot be preserved by rust-v0.1.0 during the rollback window.",
    )
}
