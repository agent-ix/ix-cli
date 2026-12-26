// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Read-only evidence and the publication boundary for native switches.

use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;

use super::authority::{AuthorityRecord, AuthorityStore};
use super::model::{LifecycleCode, LifecycleError, Result, storage};
use super::store::Store;
use crate::InstallScope;

/// Held from the first compatibility read until the active link is replaced.
#[must_use = "hold publication exclusion through the switch"]
#[derive(Debug)]
pub struct RollbackGuard {
    _gate: File,
    root: PathBuf,
    observed: Evidence,
}

#[derive(Debug, Eq, PartialEq)]
struct Evidence {
    generations: Vec<(PathBuf, u64, u64)>,
    authority: Option<AuthorityRecord>,
}

impl RollbackGuard {
    /// Reject a stale preflight immediately before the active link change.
    ///
    /// # Errors
    /// Returns a lifecycle error for unreadable or changed authority or module state.
    #[implements("FR-214-AC-11")]
    pub fn confirm(&self) -> std::result::Result<(), LifecycleError> {
        if inspect(&self.root, true)? != self.observed {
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
        observed: inspect(root, true)?,
    })
}

fn directory_guard(root: &Path, switch: bool) -> Result<File> {
    // Lock the directory inode, independent of an authority file or scope gate
    // that may be absent. Read-only probes do not take a publication lease.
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
        return Ok(file);
    }
    Err(storage())
}

#[implements("FR-060-AC-7", "FR-214-AC-11")]
pub(super) fn before_write(root: &Path) -> Result<File> {
    let guard = directory_guard(root, false)?;
    check(root)?;
    Ok(guard)
}

pub(super) fn check(root: &Path) -> Result<()> {
    inspect(root, false).map(drop)
}

#[implements("FR-060-AC-7", "FR-214-AC-11")]
pub(crate) fn catalog_publication(directory: &Path) -> Result<File> {
    let root = directory.parent().ok_or_else(storage)?;
    before_write(root)
}

fn inspect(root: &Path, switching: bool) -> Result<Evidence> {
    if !root.try_exists().map_err(|_| storage())? {
        return Ok(Evidence {
            generations: Vec::new(),
            authority: None,
        });
    }
    let scope = InstallScope::user(root).map_err(|_| storage())?;
    let generations = Store::new(scope.clone())?.window(switching)?;
    let authority = AuthorityStore::new(&scope).window()?;
    if crate::withdrawal::has_decisions(&root.join("marketplace"))
        .map_err(|_| super::model::invalid())?
    {
        return Err(refusal());
    }
    Ok(Evidence {
        generations,
        authority,
    })
}

pub(super) fn refusal() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::RollbackIncompatible,
        "Module authority cannot be preserved by rust-v0.1.0 during the rollback window.",
    )
}
