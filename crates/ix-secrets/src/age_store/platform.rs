// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Legacy access and serialized publication of isolated age state.

use std::collections::BTreeMap;
use std::path::Path;

use age::x25519::Identity;
use ix_trace_rs::implements;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::address::valid_component;
use crate::events::{AgeStoreState, Observation};
use crate::{DeleteStatus, Presence, SecretValue, SecretsError, SecretsErrorCode as Code};

use super::format::{self, MAX_BLOB, MAX_IDENTITY, Secrets};
use super::fs::{self, Directory};
use super::{SecretFile, Store};

pub(super) mod shared;

const IDENTITY: &str = "secrets.key";
const BLOBS: &str = "secrets.d";
const PENDING_BLOB: &str = ".write";
const MAX_IMPORT: u64 = 256 * 1024 * 1024;

struct Layout {
    published: &'static str,
    stage: &'static str,
    lock: &'static str,
}

const LEGACY: Layout = Layout {
    published: "legacy",
    stage: ".legacy-stage",
    lock: ".legacy.lock",
};
const CATALOG: Layout = Layout {
    published: "catalog",
    stage: ".catalog-stage",
    lock: ".catalog.lock",
};

const MODULE: Layout = Layout {
    published: "module",
    stage: ".module-stage",
    lock: ".module.lock",
};

fn layout(store: Store) -> Result<&'static Layout, SecretsError> {
    match store {
        Store::Shared => Err(Code::SharedAgeReadOnly.into()),
        Store::Legacy => Ok(&LEGACY),
        Store::Catalog => Ok(&CATALOG),
        Store::Module => Ok(&MODULE),
    }
}

pub(super) fn get(
    root: &Path,
    request: &SecretFile<'_>,
) -> Result<Option<SecretValue>, SecretsError> {
    Ok(read(root, request)?.map(|value| SecretValue::new(value.as_str())))
}

pub(super) fn status(root: &Path, request: &SecretFile<'_>) -> Result<Presence, SecretsError> {
    Ok(if read(root, request)?.is_some() {
        Presence::Present
    } else {
        Presence::Absent
    })
}

#[implements("FR-080-AC-1", "FR-080-AC-2", "FR-081-AC-1")]
fn read(root: &Path, request: &SecretFile<'_>) -> Result<Option<Zeroizing<String>>, SecretsError> {
    let Some(directory) = open_store(root, request.store)? else {
        return Ok(None);
    };
    let blob_name = blob_name(request.namespace);
    let blobs = fs::directory(&directory, BLOBS)?;
    let blob = match &blobs {
        Some(blobs) => fs::file(blobs, &blob_name, Code::AgeReadFailed)?,
        None if request.store == Store::Shared => None,
        None => return Err(Code::AgeReadFailed.into()),
    };
    let Some(blob) = blob else {
        let has_ciphertext = match &blobs {
            Some(blobs) => !blob_names(blobs)?.is_empty(),
            None => false,
        };
        if has_ciphertext || request.store != Store::Shared {
            identity(&directory)?;
        }
        return Ok(None);
    };
    let (_, identity) = identity(&directory)?;
    let data = fs::read(blob, MAX_BLOB, Code::AgeReadFailed)?;
    let mut values = format::decrypt(&data, &identity)?;
    Ok(values.0.remove(request.name))
}

pub(super) fn preflight(root: &Path, store: Store) -> Result<(), SecretsError> {
    layout(store)?;
    if let Some(directory) = open_store(root, store)? {
        identity(&directory)?;
        require_blobs(&directory)?;
    }
    Ok(())
}

#[implements("FR-081-AC-1", "FR-081-AC-2", "FR-081-AC-4")]
pub(super) fn set(
    root: &Path,
    request: &SecretFile<'_>,
    value: &SecretValue,
    cancelled: &dyn Fn() -> bool,
    observation: &mut Observation<'_>,
) -> Result<(), SecretsError> {
    fs::check_cancelled(cancelled)?;
    let target = layout(request.store)?;
    let parent = state_parent(root, true)?.ok_or(Code::AgeWriteFailed)?;
    let _lock = fs::lock(&parent, target.lock, cancelled)?;
    let name = blob_name(request.namespace);
    if let Some(published) = fs::directory(&parent, target.published)? {
        let (_, identity) = identity(&published)?;
        let blobs = require_blobs(&published)?;
        let existing = values(&blobs, &name, &identity)?;
        if existing.is_none() && blob_names(&blobs)?.len() == fs::MAX_NAMESPACES {
            return Err(Code::AgeLimit.into());
        }
        let mut values = existing.unwrap_or_default();
        values.0.insert(
            request.name.to_owned(),
            Zeroizing::new(value.expose_secret().to_owned()),
        );
        return replace_blob(
            &blobs,
            &name,
            &values,
            &identity,
            cancelled,
            request.store,
            observation,
        );
    }

    let identity = Identity::generate();
    let mut values = Secrets::default();
    values.0.insert(
        request.name.to_owned(),
        Zeroizing::new(value.expose_secret().to_owned()),
    );
    let (stage, blobs) = prepare_stage(&parent, target, &identity)?;
    fs::write(&blobs, &name, &format::encrypt(&values, &identity)?)?;
    observation.store(request.store, AgeStoreState::Absent, AgeStoreState::Staged);
    let result = publish_store(&parent, target, &stage, &blobs, cancelled, || {
        rustix::fs::fsync(&parent)
    });
    observation.committed(request.store, AgeStoreState::Staged, result)
}

#[implements("FR-081-AC-2", "FR-081-AC-4")]
pub(super) fn delete(
    root: &Path,
    request: &SecretFile<'_>,
    cancelled: &dyn Fn() -> bool,
    observation: &mut Observation<'_>,
) -> Result<DeleteStatus, SecretsError> {
    let target = layout(request.store)?;
    let Some(parent) = state_parent(root, false)? else {
        return Ok(DeleteStatus::AlreadyAbsent);
    };
    if fs::directory(&parent, target.published)?.is_none() {
        return Ok(DeleteStatus::AlreadyAbsent);
    }
    let _lock = fs::lock(&parent, target.lock, cancelled)?;
    let published = fs::directory(&parent, target.published)?.ok_or(Code::AgeReadFailed)?;
    let blobs = require_blobs(&published)?;
    let (_, identity) = identity(&published)?;
    let name = blob_name(request.namespace);
    let Some(mut values) = values(&blobs, &name, &identity)? else {
        return Ok(DeleteStatus::AlreadyAbsent);
    };
    if values.0.remove(request.name).is_none() {
        return Ok(DeleteStatus::AlreadyAbsent);
    }
    if values.0.is_empty() {
        fs::check_cancelled(cancelled)?;
        fs::remove_file(&blobs, &name)?;
        observation.committed(
            request.store,
            AgeStoreState::Published,
            fs::sync_after_publish(&blobs),
        )?;
    } else {
        replace_blob(
            &blobs,
            &name,
            &values,
            &identity,
            cancelled,
            request.store,
            observation,
        )?;
    }
    Ok(DeleteStatus::Deleted)
}

#[implements("FR-081-AC-2", "FR-081-AC-3", "FR-081-AC-4")]
pub(super) fn import(
    root: &Path,
    cancelled: &dyn Fn() -> bool,
    observation: &mut Observation<'_>,
) -> Result<(), SecretsError> {
    fs::check_cancelled(cancelled)?;
    let source = fs::root(root, false)?.ok_or(Code::AgeSourceMissing)?;
    let parent = state_parent(root, true)?.ok_or(Code::AgeWriteFailed)?;
    let _lock = fs::lock(&parent, LEGACY.lock, cancelled)?;
    if fs::directory(&parent, LEGACY.published)?.is_some() {
        return Err(Code::AgeDestinationOccupied.into());
    }
    let fresh_identity = Identity::generate();
    let (stage, blobs) = prepare_stage(&parent, &LEGACY, &fresh_identity)?;
    let snapshot = scan(&source, cancelled, |name, ciphertext, old_identity| {
        let values = format::decrypt(ciphertext, old_identity)?;
        fs::write(&blobs, name, &format::encrypt(&values, &fresh_identity)?)
    })?;
    observation.store(Store::Legacy, AgeStoreState::Absent, AgeStoreState::Staged);

    let recheck = || {
        let latest = fs::root(root, false)?.ok_or(Code::AgeSourceChanged)?;
        scan(&latest, cancelled, |_, _, _| Ok(()))
    };
    match recheck() {
        Ok(confirmed) if confirmed == snapshot => (),
        Err(error) if error.code() == Code::AgeInterrupted => return Err(error),
        _ => return Err(Code::AgeSourceChanged.into()),
    }
    let result = publish_store(&parent, &LEGACY, &stage, &blobs, cancelled, || {
        rustix::fs::fsync(&parent)
    });
    observation.committed(Store::Legacy, AgeStoreState::Staged, result)
}

#[derive(Eq, PartialEq)]
struct Snapshot {
    identity: [u8; 32],
    blobs: BTreeMap<String, [u8; 32]>,
}

fn scan(
    source: &Directory,
    cancelled: &dyn Fn() -> bool,
    mut visit: impl FnMut(&str, &[u8], &Identity) -> Result<(), SecretsError>,
) -> Result<Snapshot, SecretsError> {
    let blobs = fs::directory(source, BLOBS)?;
    let names = match &blobs {
        Some(blobs) => blob_names(blobs)?,
        None => Vec::new(),
    };
    let (identity_hash, identity) = match identity(source) {
        Err(error) if error.code() == Code::IdentityMissing && names.is_empty() => {
            return Err(Code::AgeSourceMissing.into());
        }
        result => result?,
    };
    let mut snapshot = Snapshot {
        identity: identity_hash,
        blobs: BTreeMap::new(),
    };
    let mut size = 0_u64;
    if let Some(blobs) = blobs {
        for name in names {
            fs::check_cancelled(cancelled)?;
            let fd = fs::file(&blobs, &name, Code::AgeReadFailed)?.ok_or(Code::AgeSourceChanged)?;
            let bytes = fs::read(fd, MAX_BLOB, Code::AgeReadFailed)?;
            let observed = u64::try_from(bytes.len()).map_err(|_| Code::AgeLimit)?;
            size = size
                .checked_add(observed)
                .filter(|total| *total <= MAX_IMPORT)
                .ok_or(Code::AgeLimit)?;
            visit(&name, &bytes, &identity)?;
            snapshot.blobs.insert(name, Sha256::digest(&bytes).into());
        }
    }
    Ok(snapshot)
}

fn open_store(root: &Path, store: Store) -> Result<Option<Directory>, SecretsError> {
    match store {
        Store::Shared => fs::root(root, false),
        Store::Legacy | Store::Catalog | Store::Module => {
            let Some(parent) = state_parent(root, false)? else {
                return Ok(None);
            };
            fs::directory(&parent, layout(store)?.published)
        }
    }
}

fn state_parent(root: &Path, create: bool) -> Result<Option<Directory>, SecretsError> {
    let Some(root) = fs::root(root, create)? else {
        return Ok(None);
    };
    if create {
        let state = fs::ensure_dir(&root, "rust-state")?;
        return Ok(Some(fs::ensure_dir(&state, "age")?));
    }
    let Some(state) = fs::directory(&root, "rust-state")? else {
        return Ok(None);
    };
    fs::directory(&state, "age")
}

fn blob_name(namespace: &str) -> String {
    format!("{namespace}.age")
}

fn blob_names(blobs: &Directory) -> Result<Vec<String>, SecretsError> {
    let mut names = Vec::new();
    for name in fs::names(blobs)? {
        if Path::new(&name)
            .extension()
            .is_some_and(|suffix| suffix == "age")
        {
            let name = name.into_string().map_err(|_| Code::CiphertextInvalid)?;
            if !name.strip_suffix(".age").is_some_and(valid_component) {
                return Err(Code::CiphertextInvalid.into());
            }
            names.push(name);
        }
    }
    if names.len() > fs::MAX_NAMESPACES {
        return Err(Code::AgeLimit.into());
    }
    Ok(names)
}

fn identity(directory: &Directory) -> Result<([u8; 32], Identity), SecretsError> {
    let fd =
        fs::file(directory, IDENTITY, Code::IdentityUnreadable)?.ok_or(Code::IdentityMissing)?;
    let bytes = fs::read(fd, MAX_IDENTITY, Code::IdentityUnreadable)?;
    Ok((
        Sha256::digest(&bytes).into(),
        format::parse_identity(&bytes)?,
    ))
}

fn require_blobs(directory: &Directory) -> Result<Directory, SecretsError> {
    fs::directory(directory, BLOBS)?.ok_or_else(|| Code::AgeReadFailed.into())
}

fn values(
    blobs: &Directory,
    name: &str,
    identity: &Identity,
) -> Result<Option<Secrets>, SecretsError> {
    let Some(fd) = fs::file(blobs, name, Code::AgeReadFailed)? else {
        return Ok(None);
    };
    let bytes = fs::read(fd, MAX_BLOB, Code::AgeReadFailed)?;
    Ok(Some(format::decrypt(&bytes, identity)?))
}

fn replace_blob(
    blobs: &Directory,
    name: &str,
    values: &Secrets,
    identity: &Identity,
    cancelled: &dyn Fn() -> bool,
    store: Store,
    observation: &mut Observation<'_>,
) -> Result<(), SecretsError> {
    let binary = format::encrypt(values, identity)?;
    if fs::file(blobs, PENDING_BLOB, Code::AgeWriteFailed)?.is_some() {
        fs::remove_file(blobs, PENDING_BLOB)?;
    }
    fs::write(blobs, PENDING_BLOB, &binary)?;
    observation.store(store, AgeStoreState::Published, AgeStoreState::Replacing);
    fs::check_cancelled(cancelled)?;
    fs::replace(blobs, PENDING_BLOB, name)?;
    observation.committed(
        store,
        AgeStoreState::Replacing,
        fs::sync_after_publish(blobs),
    )
}

fn prepare_stage(
    parent: &Directory,
    layout: &Layout,
    identity: &Identity,
) -> Result<(Directory, Directory), SecretsError> {
    if let Some(abandoned) = fs::directory(parent, layout.stage)? {
        clear_stage(parent, layout, &abandoned)?;
    }
    let stage = fs::ensure_dir(parent, layout.stage)?;
    fs::write(&stage, IDENTITY, &format::identity_bytes(identity))?;
    let blobs = fs::ensure_dir(&stage, BLOBS)?;
    Ok((stage, blobs))
}

fn clear_stage(parent: &Directory, layout: &Layout, stage: &Directory) -> Result<(), SecretsError> {
    if fs::names(stage)?
        .iter()
        .any(|name| name != IDENTITY && name != BLOBS)
    {
        return Err(Code::AgeAlias.into());
    }
    if let Some(blobs) = fs::directory(stage, BLOBS)? {
        let names = blob_names(&blobs)?;
        if names.len() != fs::names(&blobs)?.len() {
            return Err(Code::AgeAlias.into());
        }
        for name in names {
            fs::file(&blobs, &name, Code::AgeWriteFailed)?.ok_or(Code::AgeWriteFailed)?;
            fs::remove_file(&blobs, &name)?;
        }
        fs::remove_dir(stage, BLOBS)?;
    }
    if fs::file(stage, IDENTITY, Code::AgeWriteFailed)?.is_some() {
        fs::remove_file(stage, IDENTITY)?;
    }
    fs::remove_dir(parent, layout.stage)
}

fn publish_store(
    parent: &Directory,
    target: &Layout,
    stage: &Directory,
    blobs: &Directory,
    cancelled: &dyn Fn() -> bool,
    confirm: impl FnOnce() -> rustix::io::Result<()>,
) -> Result<(), SecretsError> {
    fs::sync_before_publish(blobs)?;
    fs::sync_before_publish(stage)?;
    fs::check_cancelled(cancelled)?;
    fs::publish(parent, target.stage, target.published)?;
    confirm().map_err(|_| Code::AgeCommitUnconfirmed.into())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use ix_trace_rs::trace;

    use super::{Code, Identity, LEGACY, fs, prepare_stage, publish_store, state_parent};

    #[test]
    #[trace("FR-081-AC-4")]
    fn a_post_publication_sync_failure_reports_the_visible_commit() {
        let root = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .expect("private fixture root");
        let root_path = root.path().canonicalize().expect("canonical fixture root");
        let parent = state_parent(&root_path, true)
            .expect("private age parent")
            .expect("created parent");
        let _lock = fs::lock(&parent, LEGACY.lock, &|| false).expect("writer lock");
        let (stage, blobs) = prepare_stage(&parent, &LEGACY, &Identity::generate())
            .expect("complete unpublished store");
        let failure = publish_store(&parent, &LEGACY, &stage, &blobs, &|| false, || {
            Err(rustix::io::Errno::IO)
        })
        .expect_err("durability check failed after the publish point");
        assert_eq!(failure.code(), Code::AgeCommitUnconfirmed);
        assert!(
            root_path
                .join("rust-state/age/legacy/secrets.key")
                .is_file()
        );
        assert!(!root_path.join("rust-state/age/.legacy-stage").exists());
    }
}
