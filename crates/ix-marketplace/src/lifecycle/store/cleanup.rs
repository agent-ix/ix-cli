// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cleanup can delete only a sealed, unreachable tree or an abandoned owned stage.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use ix_trace_rs::implements;

use super::{
    ArtifactDigest, ArtifactLimits, Result, is_current, open_read, seal_tree, storage, sync_dir,
};
use crate::lifecycle::invariants::may_reclaim;

/// Missing buckets are normal for a store that has never installed a candidate.
#[implements("FR-063-AC-11")]
pub(super) fn check_directory(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) | Err(_) => Err(storage()),
    }
}

/// An unlocked file alone says nothing about who created the surrounding directory.
/// Bind the marker to this stage before making the lock name visible to recovery.
#[implements("FR-063-AC-7", "FR-063-AC-11")]
pub(in crate::lifecycle) fn stage_owner(path: &Path, owner: &File) -> Result<[u8; 32]> {
    let mut identity = path.as_os_str().as_encoded_bytes().to_vec();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.symlink_metadata().map_err(|_| storage())?;
        identity.extend_from_slice(&metadata.dev().to_le_bytes());
        identity.extend_from_slice(&metadata.ino().to_le_bytes());
        let marker = owner.metadata().map_err(|_| storage())?;
        identity.extend_from_slice(&marker.dev().to_le_bytes());
        identity.extend_from_slice(&marker.ino().to_le_bytes());
    }
    Ok(super::hash_key(&identity))
}

#[implements("FR-063-AC-7", "FR-063-AC-11")]
pub(super) fn abandoned(path: &Path) -> Result<()> {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    let marker = path.join("owner.lock");
    let Ok(mut owner) = open_read(&marker) else {
        return Ok(());
    };
    let tag = stage_owner(path, &owner)?;
    let mut bytes = [0; 32];
    let bound = private_lock(&owner, path)
        && owner.metadata().is_ok_and(|file| file.len() == 32)
        && owner.read_exact(&mut bytes).is_ok()
        && bytes == tag;
    if may_reclaim(bound, false, || owner.try_lock().is_ok())
        && is_current(&owner, &marker)?
        && stage_owner(path, &owner)? == tag
    {
        discard(path)?;
    }
    Ok(())
}

#[implements("FR-063-AC-6", "FR-063-AC-11")]
pub(super) fn retired(path: &Path, pin_path: &Path, referenced: bool) -> Result<()> {
    let Some(key) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let Ok(seal) = ArtifactDigest::try_new(&format!("sha256:{key}")) else {
        return Ok(());
    };
    let Ok(pin) = open_read(pin_path) else {
        return Ok(());
    };
    let Ok(tree) = super::open_tree(path) else {
        return Ok(());
    };
    if may_reclaim(private_lock(&pin, path), referenced, || {
        pin.try_lock().is_ok() && tree.try_lock().is_ok()
    }) && is_current(&pin, pin_path)?
        && seal_tree(path, ArtifactLimits::default()).is_ok_and(|actual| actual == seal)
        && is_current(&tree, path)?
    {
        discard(path)?;
    }
    Ok(())
}

#[cfg(unix)]
#[expect(
    clippy::verbose_bit_mask,
    reason = "the octal mask denotes group and other permissions"
)]
fn private_lock(lock: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = lock.metadata() else {
        return false;
    };
    meta.nlink() == 1
        && meta.uid() == rustix::process::geteuid().as_raw()
        && meta.mode() & 0o077 == 0
        && path
            .symlink_metadata()
            .is_ok_and(|dir| dir.is_dir() && dir.uid() == meta.uid())
}

#[cfg(not(unix))]
fn private_lock(_lock: &File, _path: &Path) -> bool {
    false
}

#[implements("FR-063-AC-6", "FR-063-AC-7", "FR-063-AC-11")]
fn discard(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => sync_dir(path.parent().ok_or_else(storage)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(storage()),
    }
}
