// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Author-side reader and writer of the installer's package format.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;

use super::artifact::{
    ArtifactLimits, Stage, contained_file, digest, enumerate, executable, mismatch, too_large,
    unsafe_artifact,
};
use super::model::{LifecycleCode, LifecycleError, Result};
use crate::ArtifactDigest;

/// Private copy of a module directory or package, held for inspection.
///
/// The copy passed the installer's path, file-kind and size rules. It carries no
/// trust and cannot be installed. Dropping it removes the copy.
pub struct ModuleCandidate(Stage);

impl ModuleCandidate {
    /// Copies the module directory or package file at `path` into `staging`.
    ///
    /// # Errors
    /// Returns `artifact_unavailable` for a path that cannot be read, or the
    /// installer's condition for unfit content.
    #[implements("FR-136-AC-1", "FR-136-AC-2")]
    pub fn open(staging: &Path, path: &Path, limits: ArtifactLimits) -> Result<Self> {
        let path = path.canonicalize().map_err(|_| unavailable())?;
        if path.is_dir() {
            return Stage::link(staging, &path, limits).map(Self);
        }
        let file = crate::storage::open_regular(&path).map_err(|_| unavailable())?;
        let mut bytes = Vec::new();
        file.take(limits.package_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable())?;
        Self::unpack(staging, bytes, limits)
    }

    fn unpack(staging: &Path, bytes: Vec<u8>, limits: ArtifactLimits) -> Result<Self> {
        let expected = digest(&bytes)?;
        Stage::package(staging, Box::new(io::Cursor::new(bytes)), &expected, limits).map(Self)
    }

    /// Returns the copied module directory.
    #[must_use]
    pub fn content(&self) -> PathBuf {
        self.0.content()
    }

    /// Reports whether `member` is a regular file with an executable permission.
    #[must_use]
    pub fn is_executable(&self, member: &str) -> bool {
        contained_file(&self.content(), member)
            .and_then(|file| file.metadata())
            .is_ok_and(|metadata| executable(&metadata))
    }

    /// Encodes the copy as a package that the installer extracts to the same content.
    ///
    /// The bytes depend only on member paths, contents and executable flags.
    ///
    /// # Errors
    /// Returns `artifact_limit_exceeded` when the package is too large to install
    /// and `unsafe_artifact` for a path that the format cannot represent.
    #[implements("FR-138-AC-1", "FR-138-AC-4")]
    pub fn package(&self, limits: ArtifactLimits) -> Result<ModulePackage> {
        let content = self.content();
        let members = enumerate(&content, limits)?;
        let size = members.iter().map(|member| member.size).sum::<u64>();
        if size > limits.package_bytes {
            return Err(too_large());
        }
        let mut archive = tar::Builder::new(Vec::new());
        for member in members {
            let mut header = tar::Header::new_ustar();
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header.set_size(member.size);
            header
                .set_path(&member.name)
                .map_err(|_| unsafe_artifact())?;
            if member.directory {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_cksum();
                archive.append(&header, io::empty())
            } else {
                let file = contained_file(&content, &member.name).map_err(|_| unsafe_artifact())?;
                let runs = executable(&file.metadata().map_err(|_| unsafe_artifact())?);
                header.set_mode(if runs { 0o755 } else { 0o644 });
                header.set_cksum();
                archive.append(&header, file)
            }
            .map_err(|_| unsafe_artifact())?;
        }
        let bytes = archive.into_inner().map_err(|_| unsafe_artifact())?;
        let staging = self.0.directory.path();
        let reopened = Self::unpack(staging, bytes.clone(), limits)?;
        if reopened.0.seal != self.0.seal {
            return Err(mismatch());
        }
        Ok(ModulePackage {
            digest: digest(&bytes)?,
            bytes,
        })
    }
}

/// Complete package bytes with their digest.
pub struct ModulePackage {
    bytes: Vec<u8>,
    digest: ArtifactDigest,
}

impl ModulePackage {
    /// Returns the bytes to publish.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the digest that a catalog release and a resolution lock name.
    #[must_use]
    pub fn digest(&self) -> &ArtifactDigest {
        &self.digest
    }
}

fn unavailable() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ArtifactUnavailable,
        "The module directory or package cannot be read.",
    )
}
