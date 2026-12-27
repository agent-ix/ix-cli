// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Packages one built `ix` binary per platform as a native archive and npm packages,
//! and stages candidates beside an installed `ix` (FR-214). Nothing here uploads.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write as _};
use std::path::Path;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;

mod archive;
mod npm;
mod preflight;
mod record;
mod staging;

pub use archive::archive;
pub use npm::assemble;
pub use record::{Artifact, Candidate, Inputs, Inventory, OptionalModule, Previous, Record};
pub use staging::{install, rollback};

/// Why a candidate operation was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Code {
    /// The binary did not give a usable identity, or was not built from a clean commit.
    Identity,
    /// An input of the build is absent from its commit.
    Inputs,
    /// Two records, or a record and its bytes, disagree.
    Mismatch,
    /// The target binary cannot use the state of the active one.
    Incompatible,
    /// This platform has no candidate.
    Platform,
    /// A file or program could not be used.
    Storage,
}

/// A refusal with the fact that caused it.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    code: Code,
    message: String,
}

impl Error {
    fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn storage(path: &Path) -> impl FnOnce(std::io::Error) -> Self {
        move |error| Self::new(Code::Storage, format!("{}: {error}", path.display()))
    }

    /// The stable reason.
    #[must_use]
    pub const fn code(&self) -> Code {
        self.code
    }
}

type Result<T, E = Error> = std::result::Result<T, E>;

/// Largest unpacked archive member that is read into memory.
pub(crate) const MAX_ARCHIVE_MEMBER: u64 = 512 * 1024 * 1024;
/// Largest packed candidate archive read from disk or materialized in aggregate.
pub(crate) const MAX_ARCHIVE_TOTAL: u64 = 1024 * 1024 * 1024;
/// Maximum number of entries inspected in a candidate archive.
pub(crate) const MAX_ARCHIVE_ENTRIES: usize = 16_384;

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(Error::storage(path))
}

fn read_bounded(reader: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > limit) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "archive member exceeds the unpacked size limit",
        ));
    }
    Ok(bytes)
}

/// Writes a complete new file. An existing one is never replaced.
fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(directory).map_err(Error::storage(directory))?;
    file.write_all(bytes).map_err(Error::storage(path))?;
    file.as_file().sync_all().map_err(Error::storage(path))?;
    file.persist_noclobber(path)
        .map_err(|error| Error::storage(path)(error.error))?;
    Ok(())
}

/// Packs files without times or owners, so equal input gives equal bytes.
fn pack(files: &[(&str, &[u8], u32)]) -> std::io::Result<Vec<u8>> {
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::best()));
    for &(name, bytes, mode) in files {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(mode);
        archive.append_data(&mut header, name, bytes)?;
    }
    archive.into_inner()?.finish()
}

/// Reads the requested regular files while bounding the complete archive walk.
fn unpack(archive: &[u8], names: &[String]) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    if names.len() > MAX_ARCHIVE_ENTRIES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the candidate requests too many archive entries",
        ));
    }
    let wanted = names.iter().cloned().collect::<BTreeSet<_>>();
    let mut found = BTreeMap::new();
    let mut entries = 0_usize;
    let mut total = 0_u64;
    for entry in tar::Archive::new(GzDecoder::new(archive)).entries()? {
        let entry = entry?;
        entries = entries.checked_add(1).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "archive entry count overflow",
            )
        })?;
        if entries > MAX_ARCHIVE_ENTRIES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the archive has too many entries",
            ));
        }
        total = total
            .checked_add(entry.size())
            .filter(|size| *size <= MAX_ARCHIVE_TOTAL)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the archive exceeds the total unpacked size limit",
                )
            })?;
        let Some(name) = entry.path()?.to_str().map(str::to_owned) else {
            continue;
        };
        if !wanted.contains(&name) {
            continue;
        }
        if !entry.header().entry_type().is_file() || found.contains_key(&name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a requested archive member is not a unique regular file",
            ));
        }
        let bytes = read_bounded(entry, MAX_ARCHIVE_MEMBER)?;
        found.insert(name, bytes);
    }
    Ok(found)
}
