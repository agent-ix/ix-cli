// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Packages one built `ix` binary per platform as a native archive and npm packages,
//! and stages candidates beside an installed `ix` (FR-214). Only [`release::publish`] uploads.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Read, Write as _};
use std::path::Path;
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;

mod archive;
mod catalog;
mod npm;
mod preflight;
mod record;
pub mod release;
mod specifications;
mod staging;

pub use archive::archive;
pub use catalog::bundled_catalog;
pub use npm::{assemble, assemble_approved};
pub use record::{
    Artifact, Candidate, Inputs, Inventory, OptionalModule, Previous, Record, targets,
};
pub use staging::{install, rollback};

/// Why a candidate operation was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Code {
    /// The binary did not give a usable identity, or was not built from a clean commit.
    Identity,
    /// An input is absent or unusable: a file of the commit, or a part of the official catalog.
    Inputs,
    /// Two records, or a record and its bytes, disagree.
    Mismatch,
    /// The target binary cannot use the state of the active one.
    Incompatible,
    /// This platform has no candidate.
    Platform,
    /// The candidate may not be published, or its approval is not usable.
    Approval,
    /// npm or npmjs failed.
    Registry,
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

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Runs a program that this process may just have written, and collects its output.
///
/// A child that another thread starts holds the file open for writing until its own exec, so
/// the start can fail for a moment with `ExecutableFileBusy`.
fn output(command: &mut Command) -> std::io::Result<Output> {
    for _ in 0..100 {
        match command.output() {
            Err(error) if error.kind() == ErrorKind::ExecutableFileBusy => {
                thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
    command.output()
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(Error::storage(path))
}

fn read_bounded(reader: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > limit) {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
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

/// Reads the first member of each wanted name from a packed archive, in one pass.
fn unpack(archive: &[u8], wanted: &BTreeSet<&str>) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    members(GzDecoder::new(archive), wanted)
}

/// Reads the first member of each wanted name from a tar stream, in one pass.
fn members(tar: impl Read, wanted: &BTreeSet<&str>) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    let mut found = BTreeMap::new();
    for entry in tar::Archive::new(tar).entries()? {
        if found.len() == wanted.len() {
            break;
        }
        let entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(name) = path.to_str().filter(|name| wanted.contains(name)) else {
            continue;
        };
        if !found.contains_key(name) {
            found.insert(name.to_owned(), read_bounded(entry, MAX_ARCHIVE_MEMBER)?);
        }
    }
    Ok(found)
}
