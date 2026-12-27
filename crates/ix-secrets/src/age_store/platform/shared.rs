// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Takeover of the shared age store, and Rust writes to it (FR-204).
//!
//! The npm `ix` takes no lock on this store. A write therefore needs the operator's
//! takeover record, finds no TypeScript `ix` on `PATH`, and compares the stored bytes with
//! the ones it read before it replaces them.

use std::ffi::OsStr;
use std::path::Path;

use age::x25519::Identity;
use ix_trace_rs::implements;
use rustix::fd::OwnedFd;
use zeroize::Zeroizing;

use super::super::format::{self, MAX_BLOB, Secrets};
use super::super::fs::{self, Directory};
use super::super::{SecretFile, typescript};
use super::{BLOBS, IDENTITY, PENDING_BLOB, blob_name, blob_names, identity, scan, state_parent};
use crate::events::{AgeStore, AgeStoreState, Observation};
use crate::policy::SharedWriter;
use crate::{DeleteStatus, SecretValue, SecretsError, SecretsErrorCode as Code};

/// Names the shared store's writer. Only the exact record gives it to Rust.
const RECORD: &str = "shared-writer.json";
const RECORD_BYTES: &[u8] = b"{\"version\":1,\"writer\":\"rust\"}\n";
const PENDING_RECORD: &str = ".shared-writer";
const PENDING_IDENTITY: &str = ".secrets.key.write";
const LOCK: &str = ".shared.lock";

/// Reads the writer of the shared store. Without a valid record it is the npm `ix`.
pub(in crate::age_store) fn writer(root: &Path) -> Result<SharedWriter, SecretsError> {
    match state_parent(root, false)? {
        Some(parent) => recorded_writer(&parent),
        None => Ok(SharedWriter::Npm),
    }
}

fn recorded_writer(parent: &Directory) -> Result<SharedWriter, SecretsError> {
    let Some(fd) = fs::file(parent, RECORD, Code::AgeReadFailed)? else {
        return Ok(SharedWriter::Npm);
    };
    let bytes = fs::read(fd, 1024, Code::AgeReadFailed)?;
    Ok(if bytes.as_slice() == RECORD_BYTES {
        SharedWriter::Rust
    } else {
        SharedWriter::Npm
    })
}

/// Checks a takeover without changing anything.
#[implements("FR-204-AC-6", "FR-204-AC-7")]
pub(in crate::age_store) fn check_takeover(
    root: &Path,
    programs: Option<&OsStr>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), SecretsError> {
    typescript::refuse(programs)?;
    let Some(store) = fs::root(root, false)? else {
        return Ok(());
    };
    match scan(&store, cancelled, |_, ciphertext, identity| {
        format::decrypt(ciphertext, identity).map(drop)
    }) {
        Err(error) if error.code() != Code::AgeSourceMissing => Err(error),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Records that Rust writes the shared store. Returns whether the record is new.
#[implements("FR-204-AC-1", "FR-204-AC-6", "FR-204-AC-7")]
pub(in crate::age_store) fn take_over(
    root: &Path,
    programs: Option<&OsStr>,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, SecretsError> {
    check_takeover(root, programs, cancelled)?;
    let parent = state_parent(root, true)?.ok_or(Code::AgeWriteFailed)?;
    let _lock = fs::lock(&parent, LOCK, cancelled)?;
    // A record that cannot be read gives no authority and is replaced.
    if matches!(recorded_writer(&parent), Ok(SharedWriter::Rust)) {
        return Ok(false);
    }
    stage(&parent, PENDING_RECORD, RECORD_BYTES)?;
    fs::check_cancelled(cancelled)?;
    fs::replace(&parent, PENDING_RECORD, RECORD)?;
    fs::sync_after_publish(&parent)?;
    Ok(true)
}

/// Returns the shared store to the npm `ix`. Returns whether a record was removed.
#[implements("FR-204-AC-6")]
pub(in crate::age_store) fn undo_takeover(
    root: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, SecretsError> {
    let Some(parent) = state_parent(root, false)? else {
        return Ok(false);
    };
    let _lock = fs::lock(&parent, LOCK, cancelled)?;
    if !fs::names(&parent)?.iter().any(|name| name == RECORD) {
        return Ok(false);
    }
    fs::remove_file(&parent, RECORD)?;
    fs::sync_after_publish(&parent)?;
    Ok(true)
}

/// The shared store with write authority. The authority ends with the held lock.
struct Writable {
    store: Directory,
    _lock: OwnedFd,
}

impl Writable {
    #[implements("FR-204-AC-5", "FR-204-AC-6")]
    fn open(
        root: &Path,
        programs: Option<&OsStr>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, SecretsError> {
        let parent = state_parent(root, false)?.ok_or(Code::SharedAgeReadOnly)?;
        let lock = fs::lock(&parent, LOCK, cancelled)?;
        // An undo can complete while this writer waits for the lock.
        if recorded_writer(&parent)? != SharedWriter::Rust {
            return Err(Code::SharedAgeReadOnly.into());
        }
        typescript::refuse(programs)?;
        Ok(Self {
            store: fs::root(root, false)?.ok_or(Code::AgeReadFailed)?,
            _lock: lock,
        })
    }
}

/// Checks a later write to the shared store without changing anything.
#[implements("FR-204-AC-6")]
pub(in crate::age_store) fn preflight(
    root: &Path,
    programs: Option<&OsStr>,
) -> Result<(), SecretsError> {
    typescript::refuse(programs)?;
    let store = fs::root(root, false)?.ok_or(Code::AgeReadFailed)?;
    let blobs = fs::directory(&store, BLOBS)?;
    match identity(&store) {
        Err(error) if error.code() == Code::IdentityMissing && is_empty(blobs.as_ref())? => Ok(()),
        result => result.map(drop),
    }
}

fn is_empty(blobs: Option<&Directory>) -> Result<bool, SecretsError> {
    Ok(match blobs {
        Some(blobs) => blob_names(blobs)?.is_empty(),
        None => true,
    })
}

#[implements("FR-204-AC-1", "FR-204-AC-2")]
pub(in crate::age_store) fn set(
    root: &Path,
    programs: Option<&OsStr>,
    request: &SecretFile<'_>,
    value: &SecretValue,
    cancelled: &dyn Fn() -> bool,
    observation: &mut Observation<'_>,
) -> Result<(), SecretsError> {
    fs::check_cancelled(cancelled)?;
    let Writable { store, _lock } = Writable::open(root, programs, cancelled)?;
    let known = fs::directory(&store, BLOBS)?;
    let (digest, key) = match identity(&store) {
        Err(error) if error.code() == Code::IdentityMissing && is_empty(known.as_ref())? => {
            create_identity(&store)?;
            identity(&store)?
        }
        result => result?,
    };
    let blobs = match known {
        Some(blobs) => blobs,
        None => fs::ensure_dir(&store, BLOBS)?,
    };
    let name = blob_name(request.namespace);
    let original = stored(&blobs, &name)?;
    let mut values = match &original {
        Some(ciphertext) => format::decrypt(ciphertext, &key)?,
        None if blob_names(&blobs)?.len() == fs::MAX_NAMESPACES => {
            return Err(Code::AgeLimit.into());
        }
        None => Secrets::default(),
    };
    values.0.insert(
        request.name.to_owned(),
        Zeroizing::new(value.expose_secret().to_owned()),
    );
    let observed = Observed {
        store: &store,
        blobs: &blobs,
        name: &name,
        digest,
        original,
    };
    commit(&observed, &values, &key, cancelled, observation)
}

#[implements("FR-204-AC-1", "FR-204-AC-2")]
pub(in crate::age_store) fn delete(
    root: &Path,
    programs: Option<&OsStr>,
    request: &SecretFile<'_>,
    cancelled: &dyn Fn() -> bool,
    observation: &mut Observation<'_>,
) -> Result<DeleteStatus, SecretsError> {
    let Writable { store, _lock } = Writable::open(root, programs, cancelled)?;
    let Some(blobs) = fs::directory(&store, BLOBS)? else {
        return Ok(DeleteStatus::AlreadyAbsent);
    };
    let name = blob_name(request.namespace);
    let Some(ciphertext) = stored(&blobs, &name)? else {
        return Ok(DeleteStatus::AlreadyAbsent);
    };
    let (digest, key) = identity(&store)?;
    let mut values = format::decrypt(&ciphertext, &key)?;
    if values.0.remove(request.name).is_none() {
        return Ok(DeleteStatus::AlreadyAbsent);
    }
    let observed = Observed {
        store: &store,
        blobs: &blobs,
        name: &name,
        digest,
        original: Some(ciphertext),
    };
    commit(&observed, &values, &key, cancelled, observation)?;
    Ok(DeleteStatus::Deleted)
}

fn commit(
    observed: &Observed<'_>,
    values: &Secrets,
    key: &Identity,
    cancelled: &dyn Fn() -> bool,
    events: &mut Observation<'_>,
) -> Result<(), SecretsError> {
    let subject = AgeStore::Shared;
    let mut state = AgeStoreState::Published;
    let result = observed.commit(
        values,
        key,
        cancelled,
        || {
            events.store(subject, state, AgeStoreState::Replacing);
            state = AgeStoreState::Replacing;
        },
        || rustix::fs::fsync(observed.blobs),
    );
    events.committed(subject, state, result)
}

/// A namespace file as it was read, for the comparison before its replacement.
struct Observed<'a> {
    store: &'a Directory,
    blobs: &'a Directory,
    name: &'a str,
    /// Digest of the identity file.
    digest: [u8; 32],
    /// Ciphertext, or `None` for a namespace without a file.
    original: Option<Zeroizing<Vec<u8>>>,
}

impl Observed<'_> {
    #[implements("FR-204-AC-2")]
    fn require_unchanged(&self) -> Result<(), SecretsError> {
        match identity(self.store) {
            Ok((digest, _)) if digest == self.digest => (),
            Ok(_) => return Err(Code::AgeBusy.into()),
            Err(error) => match error.code() {
                Code::IdentityMissing
                | Code::IdentityInvalid
                | Code::AgeLimit
                | Code::AgeAlias
                | Code::PermissionsDenied => return Err(Code::AgeBusy.into()),
                _ => return Err(error),
            },
        }
        match stored(self.blobs, self.name) {
            Ok(current) if current == self.original => Ok(()),
            Ok(_) => Err(Code::AgeBusy.into()),
            Err(error) => match error.code() {
                Code::AgeAlias | Code::PermissionsDenied | Code::AgeLimit => {
                    Err(Code::AgeBusy.into())
                }
                _ => Err(error),
            },
        }
    }

    #[implements("FR-204-AC-2")]
    fn commit(
        &self,
        values: &Secrets,
        key: &Identity,
        cancelled: &dyn Fn() -> bool,
        staged: impl FnOnce(),
        confirm: impl FnOnce() -> rustix::io::Result<()>,
    ) -> Result<(), SecretsError> {
        if values.0.is_empty() {
            fs::check_cancelled(cancelled)?;
            self.require_unchanged()?;
            fs::remove_file(self.blobs, self.name)?;
        } else {
            self.replace(values, key, cancelled, staged)?;
        }
        confirm().map_err(|_| Code::AgeCommitUnconfirmed.into())
    }

    fn replace(
        &self,
        values: &Secrets,
        key: &Identity,
        cancelled: &dyn Fn() -> bool,
        staged: impl FnOnce(),
    ) -> Result<(), SecretsError> {
        stage(self.blobs, PENDING_BLOB, &format::encrypt(values, key)?)?;
        staged();
        let published = fs::check_cancelled(cancelled)
            .and_then(|()| self.require_unchanged())
            .and_then(|()| match self.original {
                Some(_) => fs::replace(self.blobs, PENDING_BLOB, self.name),
                None => create(self.blobs, PENDING_BLOB, self.name),
            });
        if published.is_err() {
            // The first failure is the one to report. The next writer also clears the stage.
            drop(fs::remove_file(self.blobs, PENDING_BLOB));
        }
        published
    }
}

fn stored(blobs: &Directory, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, SecretsError> {
    fs::file(blobs, name, Code::AgeReadFailed)?
        .map(|fd| fs::read(fd, MAX_BLOB, Code::AgeReadFailed))
        .transpose()
}

fn create_identity(store: &Directory) -> Result<(), SecretsError> {
    let bytes = format::identity_bytes(&Identity::generate());
    stage(store, PENDING_IDENTITY, &bytes)?;
    let published = create(store, PENDING_IDENTITY, IDENTITY);
    if published.is_err() {
        // The first failure is the one to report. The next writer also clears the stage.
        drop(fs::remove_file(store, PENDING_IDENTITY));
    }
    published?;
    fs::sync_after_publish(store)
}

/// Publishes a file that was absent. Another writer's file is kept.
fn create(directory: &Directory, stage: &str, name: &str) -> Result<(), SecretsError> {
    fs::publish(directory, stage, name).map_err(|error| {
        if error.code() == Code::AgeDestinationOccupied {
            Code::AgeBusy.into()
        } else {
            error
        }
    })
}

/// Writes a pending file and replaces one that an interrupted writer left.
fn stage(directory: &Directory, name: &str, bytes: &[u8]) -> Result<(), SecretsError> {
    if fs::file(directory, name, Code::AgeWriteFailed)?.is_some() {
        fs::remove_file(directory, name)?;
    }
    fs::write(directory, name, bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;

    use ix_trace_rs::trace;

    use super::{
        BLOBS, Code, IDENTITY, Identity, Observed, PENDING_BLOB, Secrets, Zeroizing, format, fs,
        identity, stored,
    };

    #[test]
    #[trace("FR-204-AC-2")]
    fn sync_failure_reports_a_visible_shared_replacement_or_removal()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let path = temp.path().canonicalize()?;
        let store = fs::root(&path, false)?.ok_or("fixture root")?;
        let blobs = fs::ensure_dir(&store, BLOBS)?;
        fs::write(
            &store,
            IDENTITY,
            &format::identity_bytes(&Identity::generate()),
        )?;
        let (digest, key) = identity(&store)?;
        let name = "core.age";
        let values = |value: &str| {
            Secrets([("example".to_owned(), Zeroizing::new(value.to_owned()))].into())
        };
        let original = format::encrypt(&values("before"), &key)?;
        fs::write(&blobs, name, &original)?;
        for (next, expected) in [(values("after"), Some("after")), (Secrets::default(), None)] {
            let observed = Observed {
                store: &store,
                blobs: &blobs,
                name,
                digest,
                original: stored(&blobs, name)?,
            };
            let failure = observed
                .commit(&next, &key, &|| false, || {}, || Err(rustix::io::Errno::IO))
                .expect_err("publication succeeded but sync failed");
            assert_eq!(failure.code(), Code::AgeCommitUnconfirmed);
            let visible = stored(&blobs, name)?;
            let decrypted = visible
                .as_ref()
                .map(|ciphertext| format::decrypt(ciphertext, &key))
                .transpose()?;
            let result = decrypted
                .as_ref()
                .and_then(|values| values.0.get("example"))
                .map(|value| value.as_str());
            assert_eq!(result, expected);
            assert_eq!(visible.is_some(), expected.is_some());
            assert!(fs::file(&blobs, PENDING_BLOB, Code::AgeReadFailed)?.is_none());
        }
        Ok(())
    }
}
