// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Versioned source snapshots and atomic publication under an IX-owned directory (FR-073, FR-074).

use std::fs::{DirBuilder, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::index::{encode, index_too_large};
use crate::{
    CatalogCredentialRef, CatalogError, CatalogErrorCode, CatalogIndex, CatalogSource,
    CatalogSourceId, INDEX_FILENAME, MAX_INDEX_BYTES, PublisherId, SourceLocation,
};

const PUBLIC_SNAPSHOT_VERSION: u8 = 1;
const PRIVATE_SNAPSHOT_VERSION: u8 = 2;
const MAX_SNAPSHOT_BYTES: usize = MAX_INDEX_BYTES + 16 * 1024;

/// Directory reserved for marketplace snapshots by the host.
#[derive(Clone, Debug)]
pub struct CatalogCache {
    endpoints: Vec<crate::HttpsEndpoint>,
    reserved: std::collections::BTreeSet<String>,
    registry: PathBuf,
    path: PathBuf,
    /// Directory of the catalog that the distribution carries, if it carries one.
    bundle: Option<PathBuf>,
}

impl CatalogCache {
    /// Selects a cache directory without creating or reading it.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self {
            endpoints: Vec::new(),
            reserved: std::collections::BTreeSet::new(),
            registry: path.join("decisions"),
            path,
            bundle: None,
        }
    }

    /// Binds the distribution's private indexes and the roots they cannot assign.
    #[must_use]
    pub fn with_assignment_policy(
        mut self,
        endpoints: Vec<crate::HttpsEndpoint>,
        reserved: std::collections::BTreeSet<String>,
    ) -> Self {
        self.endpoints = endpoints;
        self.reserved = reserved;
        self
    }

    #[implements("FR-200-AC-5")]
    pub(crate) fn validate_source(
        &self,
        source: &CatalogSource,
        index: &CatalogIndex,
    ) -> Result<(), CatalogError> {
        let trusted = self.trusted(source);
        index.check_source(source, trusted)?;
        if index
            .assignments()
            .iter()
            .any(|item| self.reserved.contains(item.root.as_str()))
        {
            return Err(crate::index::index_invalid(
                "the source cannot assign this command root",
            ));
        }
        Ok(())
    }

    #[implements("FR-202-AC-5", "FR-202-AC-1")]
    pub(crate) fn origin(&self, source: &CatalogSource, publisher: &str) -> crate::ModuleOrigin {
        source.module_origin(publisher, &self.endpoints)
    }

    pub(crate) fn trusted(&self, source: &CatalogSource) -> bool {
        !self.reserved.is_empty()
            && matches!(source.location(), SourceLocation::Private { .. })
            && self.origin(source, crate::OFFICIAL_PUBLISHER) == crate::ModuleOrigin::FirstParty
    }

    /// Reads approved-source assignments without fetching or accepting stale registrations.
    ///
    /// # Errors
    /// Rejects an unreadable private snapshot or conflicting assignments.
    #[implements("FR-200-AC-4", "FR-200-AC-5")]
    pub fn assignments(
        &self,
        sources: &[CatalogSource],
    ) -> Result<Vec<(CatalogSourceId, crate::RootAssignment)>, CatalogError> {
        let mut roots = std::collections::BTreeSet::new();
        let mut result = Vec::new();
        for source in sources {
            if !self.trusted(source) {
                continue;
            }
            if let Some(snapshot) = self.read(source)? {
                for assignment in snapshot.index.assignments() {
                    if !roots.insert(assignment.root.clone()) {
                        return Err(crate::index::index_invalid(
                            "multiple indexes assign the same root",
                        ));
                    }
                    result.push((source.id().clone(), assignment.clone()));
                }
            }
        }
        Ok(result)
    }

    /// Keeps withdrawal decisions with the source registry, outside the snapshot cache.
    #[must_use]
    pub fn with_registry(mut self, directory: impl Into<PathBuf>) -> Self {
        self.registry = directory.into();
        self
    }

    #[implements("FR-203-AC-3", "FR-203-AC-7")]
    pub(crate) fn observe(
        &self,
        source: &CatalogSource,
        index: &mut CatalogIndex,
    ) -> Result<(), CatalogError> {
        // Opening a previously accepted snapshot must stay read-only during a
        // switch. Only a decision already present in the bound ledger can apply.
        let binding = registration(source)?;
        let decisions = crate::withdrawal::retained(&self.registry, &binding, index)?;
        index.apply_withdrawals(decisions);
        Ok(())
    }

    #[implements("FR-203-AC-3", "FR-203-AC-7", "FR-203-AC-8", "FR-060-AC-10")]
    fn merge_decisions(
        &self,
        source: &SnapshotSource,
        index: &mut CatalogIndex,
        publish: impl FnOnce() -> Result<(), CatalogError>,
    ) -> Result<(), CatalogError> {
        if !crate::lifecycle::window::CATALOG_WRITER && !index.withdrawals().is_empty() {
            return Err(crate::withdrawal::rollback_refusal());
        }
        let _publication = crate::lifecycle::window::catalog_publication(&self.registry)
            .map_err(|error| catalog_publication_failure(&error))?;
        let binding = source.registration()?;
        let registry = crate::CatalogSources::new(&self.registry);
        if index.withdrawals().is_empty()
            && !self.registry.try_exists().map_err(|e| write_failed(&e))?
        {
            return publish();
        }
        create_private_dir(&self.registry)?;
        let _guard = registry.lock()?;
        if !matches!(source, SnapshotSource::Registered(item) if matches!(item.location(), SourceLocation::Official { .. }))
            && self
                .registry
                .join("sources.json")
                .try_exists()
                .map_err(|e| write_failed(&e))?
            && !registry
                .list()?
                .iter()
                .any(|item| &SnapshotSource::bind(item) == source)
        {
            return Err(cache_invalid());
        }
        let decisions = crate::withdrawal::record(&self.registry, &binding, index)?;
        publish()?;
        index.apply_withdrawals(decisions);
        Ok(())
    }

    /// Adds the directory that can hold a part of the official catalog with its packages.
    #[must_use]
    pub fn with_bundle(mut self, directory: impl Into<PathBuf>) -> Self {
        self.bundle = Some(directory.into());
        self
    }

    /// The directory and the index of the bundled catalog, which only the official source has.
    #[implements("FR-186-AC-6")]
    pub(crate) fn bundled(
        &self,
        source: &CatalogSource,
    ) -> Result<Option<(PathBuf, CatalogIndex)>, CatalogError> {
        let Some(bundle) = &self.bundle else {
            return Ok(None);
        };
        if !matches!(source.location(), SourceLocation::Official { .. }) {
            return Ok(None);
        }
        let invalid = || {
            CatalogError::new(
                CatalogErrorCode::IndexInvalid,
                "the bundled catalog is invalid",
            )
        };
        let file = match open_regular(&bundle.join(INDEX_FILENAME)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(invalid()),
        };
        let bytes = read_bounded(file, MAX_INDEX_BYTES).map_err(|_| invalid())?;
        let mut index = CatalogIndex::decode(&bytes)?;
        self.validate_source(source, &index)?;
        self.observe(source, &mut index)?;
        Ok(Some((bundle.clone(), index)))
    }

    #[implements("FR-073-AC-2", "FR-073-AC-4")]
    pub(crate) fn read(&self, source: &CatalogSource) -> Result<Option<Snapshot>, CatalogError> {
        let path = self.path(source.id());
        let file = match open_regular(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(cache_invalid().with_context("io", error.kind().to_string())),
        };
        let bytes = read_bounded(file, MAX_SNAPSHOT_BYTES).map_err(|_| cache_invalid())?;
        let mut snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(|_| cache_invalid())?;
        if snapshot.version != snapshot.source.version()
            || snapshot.index.publisher() != snapshot.source.publisher()
        {
            return Err(cache_invalid());
        }
        if snapshot.source != SnapshotSource::bind(source) {
            return Ok(None);
        }
        self.validate_source(source, &snapshot.index)
            .map_err(|_| cache_invalid())?;
        self.observe(source, &mut snapshot.index)?;
        Ok(Some(snapshot))
    }

    #[implements("FR-073-AC-2", "FR-073-AC-4")]
    pub(crate) fn publish(&self, snapshot: &mut Snapshot) -> Result<(), CatalogError> {
        let bytes = encode(snapshot, MAX_SNAPSHOT_BYTES)?;
        self.merge_decisions(&snapshot.source, &mut snapshot.index, || {
            create_private_dir(&self.path)?;
            publish_bytes(&self.path, &self.path(snapshot.source.id()), &bytes)
        })
    }

    fn path(&self, source: &CatalogSourceId) -> PathBuf {
        self.path.join(format!("{source}.json"))
    }
}

/// Creates each missing directory with owner-only access under any umask.
///
/// The directory can hold the credential stores, which refuse a root that others can write.
#[implements("FR-072-AC-6")]
pub(crate) fn create_private_dir(path: &Path) -> Result<(), CatalogError> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        builder.mode(0o700);
    }
    builder.create(path).map_err(|error| write_failed(&error))
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
enum SnapshotSource {
    Registered(CatalogSource),
    Private(PrivateSnapshotSource),
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateSnapshotSource {
    id: CatalogSourceId,
    publisher: PublisherId,
    credential: Option<CatalogCredentialRef>,
    endpoint_digest: [u8; 32],
}

impl SnapshotSource {
    fn registration(&self) -> Result<[u8; 32], CatalogError> {
        Ok(Sha256::digest(encode(self, MAX_SNAPSHOT_BYTES)?).into())
    }
    #[implements("FR-083-AC-3")]
    fn bind(source: &CatalogSource) -> Self {
        let SourceLocation::Private {
            endpoint,
            credential,
        } = source.location()
        else {
            return Self::Registered(source.clone());
        };
        let mut digest = Sha256::new();
        digest.update(b"ix.marketplace.private-cache-endpoint.v1\0");
        digest.update(endpoint.as_str().as_bytes());
        Self::Private(PrivateSnapshotSource {
            id: source.id().clone(),
            publisher: source.publisher().clone(),
            credential: credential.clone(),
            endpoint_digest: digest.finalize().into(),
        })
    }

    fn version(&self) -> u8 {
        match self {
            Self::Registered(_) => PUBLIC_SNAPSHOT_VERSION,
            Self::Private(_) => PRIVATE_SNAPSHOT_VERSION,
        }
    }

    fn id(&self) -> &CatalogSourceId {
        match self {
            Self::Registered(source) => source.id(),
            Self::Private(source) => &source.id,
        }
    }

    fn publisher(&self) -> &PublisherId {
        match self {
            Self::Registered(source) => source.publisher(),
            Self::Private(source) => &source.publisher,
        }
    }
}

pub(crate) fn registration(source: &CatalogSource) -> Result<[u8; 32], CatalogError> {
    SnapshotSource::bind(source).registration()
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    version: u8,
    source: SnapshotSource,
    pub(crate) fetched_at: u64,
    #[serde(deserialize_with = "decode_snapshot_index")]
    pub(crate) index: CatalogIndex,
}

#[implements("FR-073-AC-4")]
fn decode_snapshot_index<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<CatalogIndex, D::Error> {
    let index = <&RawValue>::deserialize(deserializer)?;
    CatalogIndex::decode(index.get().as_bytes()).map_err(serde::de::Error::custom)
}

impl Snapshot {
    pub(crate) fn new(source: &CatalogSource, fetched_at: u64, index: CatalogIndex) -> Self {
        let source = SnapshotSource::bind(source);
        Self {
            version: source.version(),
            source,
            fetched_at,
            index,
        }
    }

    pub(crate) fn source_id(&self) -> &CatalogSourceId {
        self.source.id()
    }
}

/// Writes the complete canonical index to `directory/ix-index.json`.
///
/// # Errors
/// Returns an encoding, size or write error if the index cannot be published.
#[implements("FR-074-AC-1", "FR-074-AC-2")]
pub fn write_index(directory: &Path, index: &CatalogIndex) -> Result<(), CatalogError> {
    StagedIndex::new(directory, index)?.publish()
}

/// Complete index bytes that wait beside the index they replace.
///
/// Stage the index before publishing the files that it names. An index that cannot
/// be encoded or stored is then refused while those files are still unpublished.
/// Dropping the value removes the staged bytes.
pub struct StagedIndex {
    temporary: NamedTempFile,
    destination: PathBuf,
}

impl StagedIndex {
    /// Encodes `index` and stores its bytes in `directory` under a temporary name.
    ///
    /// # Errors
    /// Returns an encoding, size or write error. The current index is unchanged.
    #[implements("FR-138-AC-3")]
    pub fn new(directory: &Path, index: &CatalogIndex) -> Result<Self, CatalogError> {
        let bytes = encode(index, MAX_INDEX_BYTES)?;
        Ok(Self {
            temporary: stage_bytes(directory, &bytes)?,
            destination: directory.join(INDEX_FILENAME),
        })
    }

    /// Replaces the directory's `ix-index.json` in one step.
    ///
    /// # Errors
    /// Returns a write error. The current index is unchanged.
    pub fn publish(self) -> Result<(), CatalogError> {
        persist(self.temporary, &self.destination)
    }
}

pub(crate) fn publish_bytes(
    directory: &Path,
    destination: &Path,
    bytes: &[u8],
) -> Result<(), CatalogError> {
    persist(stage_bytes(directory, bytes)?, destination)
}

fn stage_bytes(directory: &Path, bytes: &[u8]) -> Result<NamedTempFile, CatalogError> {
    let mut temporary = NamedTempFile::new_in(directory).map_err(|error| write_failed(&error))?;
    temporary
        .write_all(bytes)
        .map_err(|error| write_failed(&error))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| write_failed(&error))?;
    Ok(temporary)
}

fn persist(temporary: NamedTempFile, destination: &Path) -> Result<(), CatalogError> {
    temporary
        .persist(destination)
        .map_err(|error| write_failed(&error.error))?;
    Ok(())
}

pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        let descriptor = open(
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        File::from(descriptor)
    };
    #[cfg(not(unix))]
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "catalog requires a regular file",
        ));
    }
    Ok(file)
}

pub(crate) fn read_bounded(reader: impl Read, limit: usize) -> Result<Vec<u8>, CatalogError> {
    let count = u64::try_from(limit).map_err(|_| index_too_large())?;
    let mut bytes = Vec::new();
    reader
        .take(count.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            let code = if error.kind() == io::ErrorKind::TimedOut {
                CatalogErrorCode::FetchTimedOut
            } else {
                CatalogErrorCode::FetchFailed
            };
            CatalogError::new(code, "could not read catalog bytes")
                .with_context("io", error.kind().to_string())
        })?;
    if bytes.len() > limit {
        return Err(index_too_large());
    }
    Ok(bytes)
}

fn cache_invalid() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::CacheInvalid,
        "invalid marketplace cache snapshot",
    )
}

pub(crate) fn catalog_publication_failure(
    error: &crate::lifecycle::LifecycleError,
) -> CatalogError {
    if error.code() == crate::lifecycle::LifecycleCode::RollbackIncompatible {
        return crate::withdrawal::rollback_refusal();
    }
    CatalogError::new(
        CatalogErrorCode::CacheInvalid,
        "invalid state at the catalog publication boundary",
    )
}

pub(crate) fn write_failed(error: &io::Error) -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::WriteFailed,
        "could not publish marketplace state",
    )
    .with_context("io", error.kind().to_string())
}
