// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bounded exact-byte verification, package extraction and link snapshots.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};

use super::model::{
    ArtifactAccess, ArtifactOrigin, ArtifactProvider, ArtifactRequest, LifecycleCode,
    LifecycleError, Result, storage, storage_failure,
};
use crate::{
    ArtifactDigest, ArtifactIdentity, CatalogIndex, CatalogRelease, CatalogSource, PackageLocation,
    SourceLocation,
};

/// Materialization and package limits enforced before accepting a candidate.
#[derive(Clone, Copy, Debug)]
pub struct ArtifactLimits {
    /// Maximum raw package bytes.
    pub package_bytes: u64,
    /// Maximum expanded regular-file bytes.
    pub expanded_bytes: u64,
    /// Maximum individual archive or directory entries.
    pub entries: usize,
}

impl Default for ArtifactLimits {
    /// The limits of every install, link and package.
    #[implements("FR-061-AC-4")]
    fn default() -> Self {
        Self {
            package_bytes: crate::fetch::MAX_PACKAGE_BYTES,
            expanded_bytes: 512 * 1024 * 1024,
            entries: 16_384,
        }
    }
}

impl ArtifactLimits {
    /// A single linked file or expanded archive member must fit the member
    /// budget even when plenty of total expanded space remains.
    #[implements("FR-061-AC-4")]
    fn expanded_after(self, used: u64, member: u64) -> Result<u64> {
        super::invariants::expanded_size(
            used,
            member,
            crate::fetch::MAX_PACKAGE_BYTES,
            self.expanded_bytes,
        )
        .ok_or_else(too_large)
    }
}

/// Exact artifact reads from explicitly configured local catalog indexes.
pub struct LocalArtifacts<'a> {
    sources: &'a [CatalogSource],
}

impl<'a> LocalArtifacts<'a> {
    /// Binds local retrieval to the supplied configured source view.
    #[must_use]
    pub const fn new(sources: &'a [CatalogSource]) -> Self {
        Self { sources }
    }

    #[implements("FR-116-AC-2")]
    pub(super) fn entry(
        &self,
        request: ArtifactRequest<'_>,
        cache: Option<&crate::CatalogCache>,
    ) -> Result<(PathBuf, crate::CatalogEntry)> {
        let missing = metadata_missing;
        if *request.origin != ArtifactOrigin::Catalog {
            return Err(missing());
        }
        let identity = request.identity;
        let source = self
            .sources
            .iter()
            .find(|item| item.id() == &identity.source)
            .ok_or_else(missing)?;
        let SourceLocation::Local { path } = source.location() else {
            return Err(missing());
        };
        // Only the locator below the configured directory must be free of symlinks.
        let directory = path
            .as_path()
            .parent()
            .ok_or_else(missing)?
            .canonicalize()
            .map_err(|_| missing())?;
        let file = crate::storage::open_regular(path.as_path()).map_err(|_| missing())?;
        let bytes =
            crate::storage::read_bounded(file, crate::MAX_INDEX_BYTES).map_err(|_| missing())?;
        let mut index = CatalogIndex::decode(&bytes).map_err(|_| missing())?;
        index.permitted_by(source).map_err(|_| missing())?;
        if let Some(cache) = cache {
            cache.observe(source, &mut index).map_err(|_| missing())?;
        }
        Ok((directory, entry_for(&index, identity)?.clone()))
    }

    /// Opens the package beside the configured index.
    #[implements("FR-116-AC-2", "FR-116-AC-7")]
    pub(super) fn package(&self, request: ArtifactRequest<'_>) -> Result<BesideIndex> {
        let (directory, entry) = self.entry(request, None)?;
        let release = entry.release().ok_or_else(metadata_missing)?;
        Ok(beside_index(&directory, release, request.identity))
    }
}

/// What the directory of a local or bundled index holds for one artifact.
pub(super) enum BesideIndex {
    File(File),
    /// There is no file at the locator, or no locator.
    Absent,
    /// The locator leads to something other than a contained regular file.
    Unusable,
}

#[implements("FR-116-AC-7")]
pub(super) fn beside_index(
    directory: &Path,
    release: &CatalogRelease,
    identity: &ArtifactIdentity,
) -> BesideIndex {
    let Some(locator) = package_locator(release, identity) else {
        return BesideIndex::Absent;
    };
    match contained_file(directory, locator.as_str()) {
        Ok(file) => BesideIndex::File(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => BesideIndex::Absent,
        Err(_) => BesideIndex::Unusable,
    }
}

impl ArtifactProvider for LocalArtifacts<'_> {
    #[implements("FR-202-AC-1")]
    fn review(&self, request: ArtifactRequest<'_>) -> Option<crate::ReviewRecord> {
        self.entry(request, None).ok()?.1.review().cloned()
    }

    fn registration(&self, request: ArtifactRequest<'_>) -> Option<[u8; 32]> {
        let source = self
            .sources
            .iter()
            .find(|item| item.id() == &request.identity.source)?;
        crate::storage::registration(source).ok()
    }

    fn release(
        &self,
        request: ArtifactRequest<'_>,
        _access: ArtifactAccess,
    ) -> Result<CatalogRelease> {
        let directory = request.scope.state_root().join("marketplace");
        let cache = crate::CatalogCache::new(&directory).with_registry(directory);
        self.entry(request, Some(&cache))
            .and_then(|(_, entry)| entry.release().cloned().ok_or_else(metadata_missing))
    }

    #[implements("FR-116-AC-2", "FR-116-AC-3")]
    fn open(&self, request: ArtifactRequest<'_>, access: ArtifactAccess) -> Result<Box<dyn Read>> {
        match self.package(request) {
            Ok(BesideIndex::File(file)) => Ok(Box::new(file)),
            _ => Err(artifact_missing(access)),
        }
    }
}

pub(super) fn metadata_missing() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ReleaseMetadataUnavailable,
        "Exact release metadata is unavailable.",
    )
}

pub(super) fn artifact_missing(access: ArtifactAccess) -> LifecycleError {
    match access {
        ArtifactAccess::Offline => LifecycleError::new(
            LifecycleCode::OfflineArtifactMissing,
            "The locked package is unavailable offline.",
        ),
        ArtifactAccess::Online => LifecycleError::new(
            LifecycleCode::ArtifactUnavailable,
            "The locked package is unavailable.",
        ),
    }
}

#[implements("FR-202-AC-1", "FR-202-AC-4")]
pub(super) fn entry_for<'a>(
    index: &'a CatalogIndex,
    identity: &ArtifactIdentity,
) -> Result<&'a crate::CatalogEntry> {
    if crate::withdrawal::withdrawn(index, &identity.module, &identity.version) {
        return Err(super::engine::withdrawn_release().with_module(&identity.module));
    }
    index
        .published_entries()
        .find(|(publisher, entry)| {
            publisher.as_str() == identity.module.publisher()
                && entry.name().as_str() == identity.module.name()
                && entry.version() == &identity.version
        })
        .map(|(_, entry)| entry)
        .filter(|entry| {
            entry.release().is_some_and(|release| {
                release.artifacts.iter().any(|artifact| {
                    artifact.platform == identity.platform && artifact.digest == identity.digest
                })
            })
        })
        .ok_or_else(metadata_missing)
}

pub(super) fn package_locator<'a>(
    release: &'a CatalogRelease,
    identity: &ArtifactIdentity,
) -> Option<&'a PackageLocation> {
    release
        .artifacts
        .iter()
        .find(|artifact| artifact.platform == identity.platform)
        .and_then(|artifact| artifact.location.as_ref())
}

#[cfg(unix)]
pub(super) fn contained_file(directory: &Path, path: &str) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let base = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut parent = open(directory, base | OFlags::DIRECTORY, Mode::empty())?;
    let mut segments = path.split('/').peekable();
    while let Some(component) = segments.next() {
        if matches!(component, "" | "." | "..") {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let flags = if segments.peek().is_some() {
            base | OFlags::DIRECTORY
        } else {
            base | OFlags::NONBLOCK
        };
        parent = openat(&parent, component, flags, Mode::empty())?;
    }
    let file = File::from(parent);
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}

#[cfg(not(unix))]
pub(super) fn contained_file(_directory: &Path, _path: &str) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(super) fn digest(bytes: &[u8]) -> Result<ArtifactDigest> {
    finish_hash(Sha256::new_with_prefix(bytes))
}

fn finish_hash(hash: Sha256) -> Result<ArtifactDigest> {
    ArtifactDigest::try_new(&format!("sha256:{}", hex::encode(hash.finalize())))
        .map_err(|_| storage())
}

pub(super) fn hash_key(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub(super) fn unsafe_artifact() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::UnsafeArtifact,
        "An artifact member has an unsafe path or kind.",
    )
}

pub(super) fn mismatch() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ArtifactMismatch,
        "The artifact differs from the verified content.",
    )
}

pub(super) fn too_large() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ArtifactLimitExceeded,
        "An artifact exceeds its size or entry budget.",
    )
}

pub(super) struct Stage {
    pub(super) directory: TempDir,
    _owner: File,
    pub(super) seal: ArtifactDigest,
}

impl Stage {
    #[implements("FR-063-AC-7", "FR-063-AC-11")]
    fn owned(staging: &Path) -> Result<(TempDir, File)> {
        let directory = tempfile::Builder::new()
            .prefix("candidate-")
            .tempdir_in(staging)
            .map_err(storage_failure)?;
        let marker = NamedTempFile::new_in(directory.path()).map_err(storage_failure)?;
        marker.as_file().lock().map_err(storage_failure)?;
        let stamp = super::store::stage_owner(directory.path(), marker.as_file())?;
        marker
            .as_file()
            .write_all(&stamp)
            .map_err(storage_failure)?;
        let owner = marker
            .persist(directory.path().join("owner.lock"))
            .map_err(|error| storage_failure(error.error))?;
        Ok((directory, owner))
    }

    pub(super) fn content(&self) -> PathBuf {
        self.directory.path().join("tree")
    }

    #[implements("FR-061-AC-3", "FR-061-AC-4", "FR-063-AC-7")]
    pub(super) fn package(
        staging: &Path,
        input: Box<dyn Read>,
        expected: &ArtifactDigest,
        limits: ArtifactLimits,
    ) -> Result<Self> {
        let mut bytes = Vec::new();
        let count = input
            .take(limits.package_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| {
                LifecycleError::new(
                    LifecycleCode::ArtifactUnavailable,
                    "Could not read the package.",
                )
            })?;
        if u64::try_from(count).map_err(|_| too_large())? > limits.package_bytes {
            return Err(too_large());
        }
        if digest(&bytes)? != *expected {
            return Err(mismatch());
        }
        let (directory, owner) = Self::owned(staging)?;
        let root = directory.path().join("tree");
        fs::create_dir(&root).map_err(storage_failure)?;
        extract(&root, &bytes, limits)?;
        let seal = seal_tree(&root, limits)?;
        sync_tree(&root)?;
        Ok(Self {
            directory,
            _owner: owner,
            seal,
        })
    }

    #[implements("FR-118-AC-1", "FR-118-AC-2", "FR-063-AC-7")]
    pub(super) fn link(staging: &Path, source: &Path, limits: ArtifactLimits) -> Result<Self> {
        let (directory, owner) = Self::owned(staging)?;
        let root = directory.path().join("tree");
        fs::create_dir(&root).map_err(storage_failure)?;
        let entries = enumerate(source, limits)?;
        for entry in entries {
            let target = root.join(&entry.name);
            if entry.directory {
                fs::create_dir_all(&target).map_err(materialize_failure)?;
            } else {
                let file = contained_file(source, &entry.name).map_err(|_| unsafe_artifact())?;
                let executable = executable(&file.metadata().map_err(|_| unsafe_artifact())?);
                copy_member(file, &target, entry.size, executable)?;
            }
        }
        let seal = seal_tree(&root, limits)?;
        sync_tree(&root)?;
        Ok(Self {
            directory,
            _owner: owner,
            seal,
        })
    }
}

pub(super) fn validate_member(name: &str) -> Result<()> {
    if !super::invariants::valid_member(name.as_bytes()) {
        return Err(unsafe_artifact());
    }
    Ok(())
}

fn extract(root: &Path, bytes: &[u8], limits: ArtifactLimits) -> Result<()> {
    let mut archive = tar::Archive::new(bytes);
    let mut paths = BTreeSet::new();
    let mut expanded: u64 = 0;
    for (index, entry) in archive
        .entries()
        .map_err(|_| unsafe_artifact())?
        .raw(true)
        .enumerate()
    {
        let mut entry = entry.map_err(|_| unsafe_artifact())?;
        let kind = entry.header().entry_type();
        if index >= limits.entries {
            return Err(too_large());
        }
        if !kind.is_dir() && !kind.is_file() {
            return Err(unsafe_artifact());
        }
        let name = entry.path_bytes();
        let name = std::str::from_utf8(name.as_ref()).map_err(|_| unsafe_artifact())?;
        let name = if kind.is_dir() {
            name.strip_suffix('/').unwrap_or(name)
        } else {
            name
        };
        validate_member(name)?;
        if !paths.insert(name.to_owned()) {
            return Err(unsafe_artifact());
        }
        let target = root.join(name);
        if kind.is_dir() {
            fs::create_dir_all(&target).map_err(materialize_failure)?;
        } else {
            let size = entry.size();
            expanded = limits.expanded_after(expanded, size)?;
            let execute = entry.header().mode().map_err(|_| unsafe_artifact())? & 0o111 != 0;
            copy_member(&mut entry, &target, size, execute)?;
        }
    }
    // Also catches normalized aliases among implicit paths on the target filesystem.
    let entries = enumerate(root, limits)?;
    let written: BTreeSet<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    if paths.iter().any(|path| !written.contains(path.as_str())) {
        return Err(unsafe_artifact());
    }
    Ok(())
}

/// Separates a member that the target filesystem cannot hold from a storage failure.
#[implements("FR-061-AC-4", "FR-061-AC-7")]
fn materialize_failure(error: io::Error) -> LifecycleError {
    match error.kind() {
        io::ErrorKind::AlreadyExists
        | io::ErrorKind::NotADirectory
        | io::ErrorKind::IsADirectory
        | io::ErrorKind::InvalidFilename
        | io::ErrorKind::InvalidInput
        | io::ErrorKind::InvalidData
        | io::ErrorKind::UnexpectedEof => unsafe_artifact(),
        _ => storage_failure(error),
    }
}

fn copy_member(input: impl Read, target: &Path, expected: u64, execute: bool) -> Result<()> {
    let parent = target.parent().ok_or_else(unsafe_artifact)?;
    fs::create_dir_all(parent).map_err(materialize_failure)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(materialize_failure)?;
    let actual = io::copy(&mut input.take(expected.saturating_add(1)), &mut output)
        .map_err(materialize_failure)?;
    if actual != expected {
        return Err(unsafe_artifact());
    }
    set_mode(&output, execute)?;
    output.sync_all().map_err(storage_failure)
}

#[cfg(unix)]
fn set_mode(file: &File, execute: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(if execute {
        0o500
    } else {
        0o400
    }))
    .map_err(|_| storage())
}

#[cfg(not(unix))]
fn set_mode(_file: &File, _execute: bool) -> Result<()> {
    Err(storage())
}

#[cfg(unix)]
pub(super) fn executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
pub(super) fn executable(_metadata: &fs::Metadata) -> bool {
    false
}

pub(super) struct Member {
    pub(super) name: String,
    pub(super) directory: bool,
    pub(super) size: u64,
}

pub(super) fn enumerate(root: &Path, limits: ArtifactLimits) -> Result<Vec<Member>> {
    let mut member_list = Vec::new();
    let mut pending = vec![String::new()];
    let mut expanded: u64 = 0;
    while let Some(prefix) = pending.pop() {
        for entry in fs::read_dir(root.join(&prefix)).map_err(|_| unsafe_artifact())? {
            let entry = entry.map_err(|_| unsafe_artifact())?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| unsafe_artifact())?;
            let name = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            validate_member(&name)?;
            if member_list.len() == limits.entries {
                return Err(too_large());
            }
            let metadata = entry
                .path()
                .symlink_metadata()
                .map_err(|_| unsafe_artifact())?;
            let directory = metadata.is_dir();
            if directory {
                pending.push(name.clone());
            } else if !metadata.is_file() {
                return Err(unsafe_artifact());
            }
            let size = if directory { 0 } else { metadata.len() };
            expanded = limits.expanded_after(expanded, size)?;
            member_list.push(Member {
                name,
                directory,
                size,
            });
        }
    }
    member_list.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(member_list)
}

pub(super) fn seal_tree(root: &Path, limits: ArtifactLimits) -> Result<ArtifactDigest> {
    if !root
        .symlink_metadata()
        .map_err(|_| unsafe_artifact())?
        .is_dir()
    {
        return Err(unsafe_artifact());
    }
    let mut hash = Sha256::new_with_prefix(b"ix-module-tree-v1\0");
    for member in enumerate(root, limits)? {
        let length = u32::try_from(member.name.len()).map_err(|_| too_large())?;
        hash.update(length.to_be_bytes());
        hash.update(member.name.as_bytes());
        if member.directory {
            hash.update([0]);
        } else {
            let file = contained_file(root, &member.name).map_err(|_| unsafe_artifact())?;
            let metadata = file.metadata().map_err(|_| unsafe_artifact())?;
            hash.update([if executable(&metadata) { 2 } else { 1 }]);
            hash.update(member.size.to_be_bytes());
            let count = io::copy(
                &mut file.take(member.size.saturating_add(1)),
                &mut HashWriter(&mut hash),
            )
            .map_err(|_| unsafe_artifact())?;
            if count != member.size {
                return Err(unsafe_artifact());
            }
        }
    }
    finish_hash(hash)
}

struct HashWriter<'a>(&'a mut Sha256);

impl Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn sync_tree(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root).map_err(storage_failure)? {
        let entry = entry.map_err(storage_failure)?;
        if entry.file_type().map_err(storage_failure)?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    sync_dir(root)
}

pub(super) fn sync_dir(root: &Path) -> Result<()> {
    File::open(root)
        .and_then(|directory| directory.sync_all())
        .map_err(storage_failure)
}

#[cfg(all(test, unix))]
mod tests {
    use ix_trace_rs::trace;

    use super::*;

    /// A member source that fails as a write to exhausted storage does.
    struct Failing(io::ErrorKind);

    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
    }

    #[test]
    #[trace("FR-061-AC-7", "FR-061-AC-4")]
    fn exhausted_storage_is_not_reported_as_an_unsafe_artifact()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let staging = tempfile::tempdir()?;
        for (index, (kind, text)) in [
            (io::ErrorKind::StorageFull, "no space left"),
            (io::ErrorKind::QuotaExceeded, "quota"),
            (io::ErrorKind::ReadOnlyFilesystem, "read-only"),
        ]
        .into_iter()
        .enumerate()
        {
            let target = staging.path().join(format!("member-{index}"));
            let error = copy_member(Failing(kind), &target, 1, false)
                .err()
                .ok_or("the copy succeeded")?;
            assert_eq!(error.code(), LifecycleCode::StorageUnavailable);
            assert!(error.to_string().contains(text), "{error}");
        }
        // A second member of one path is the fault of the artifact.
        let target = staging.path().join("member-0");
        let error = copy_member(&b"x"[..], &target, 1, false)
            .err()
            .ok_or("the path was replaced")?;
        assert_eq!(error.code(), LifecycleCode::UnsafeArtifact);
        Ok(())
    }
}
