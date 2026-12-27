// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! What a candidate was built from and what it contains.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    Code, Error, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_TOTAL, Result, digest, read, read_bounded, unpack,
};

/// Name of the binary in an archive.
pub(crate) const BINARY: &str = "ix";
/// Directory beside the binary where `ix` reads the catalog that it carries (FR-187).
pub(crate) const CATALOG: &str = "ix-catalog";
/// Index of a catalog, without which `ix` ignores the directory.
pub(crate) const INDEX: &str = "ix-index.json";

/// One platform in Rust's and npm's terms.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Platform {
    os: &'static str,
    arch: &'static str,
    pub(crate) target: &'static str,
    pub(crate) npm_os: &'static str,
    pub(crate) npm_cpu: &'static str,
}

const PLATFORMS: [Platform; 4] = [
    Platform {
        os: "linux",
        arch: "x86_64",
        target: "x86_64-unknown-linux-gnu",
        npm_os: "linux",
        npm_cpu: "x64",
    },
    Platform {
        os: "linux",
        arch: "aarch64",
        target: "aarch64-unknown-linux-gnu",
        npm_os: "linux",
        npm_cpu: "arm64",
    },
    Platform {
        os: "macos",
        arch: "aarch64",
        target: "aarch64-apple-darwin",
        npm_os: "darwin",
        npm_cpu: "arm64",
    },
    Platform {
        os: "macos",
        arch: "x86_64",
        target: "x86_64-apple-darwin",
        npm_os: "darwin",
        npm_cpu: "x64",
    },
];

impl Platform {
    /// The platform that runs this tool, and so the binary that it asks.
    pub(crate) fn host() -> Result<Self> {
        use std::env::consts::{ARCH, OS};
        PLATFORMS
            .into_iter()
            .find(|platform| platform.os == OS && platform.arch == ARCH)
            .ok_or_else(|| Error::new(Code::Platform, format!("{OS}/{ARCH} has no candidate")))
    }

    pub(crate) fn of(record: &Record) -> Result<Self> {
        PLATFORMS
            .into_iter()
            .find(|platform| platform.target == record.target)
            .ok_or_else(|| {
                let message = format!("{} is not a candidate platform", record.target);
                Error::new(Code::Platform, message)
            })
    }
}

/// A packaged file and its SHA-256 digest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// File name beside the record.
    pub file: String,
    /// Lowercase hexadecimal digest.
    pub sha256: String,
}

/// Everything besides the source revision that decided the build.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    /// Digest of the committed `Cargo.lock`.
    pub cargo_lock_sha256: String,
    /// Git dependencies with their exact revisions.
    pub git_sources: Vec<String>,
}

/// Command routes that need an installed module.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OptionalModule {
    /// Qualified module name.
    pub module: String,
    /// Routes that the module supplies.
    pub routes: Vec<String>,
}

/// Command routes with and without optional modules.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    /// Routes that the binary contains.
    pub standard: Vec<String>,
    /// Routes that the binary names but does not contain.
    pub optional: Vec<OptionalModule>,
}

/// One built binary and its archive.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Version that the binary reports.
    pub version: String,
    /// Source commit that the binary reports.
    pub revision: String,
    /// Rust target.
    pub target: String,
    /// License expression at that commit.
    pub license: String,
    /// Build inputs.
    pub inputs: Inputs,
    /// Digest of the binary.
    pub binary_sha256: String,
    /// Native archive.
    pub archive: Artifact,
    /// Files of the bundled catalog, named within it. Empty for the small download.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog: Vec<Artifact>,
    /// Newest glibc version that the binary needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glibc: Option<String>,
    /// Persisted record formats. Empty for a binary that does not report them.
    pub state_formats: BTreeMap<String, u8>,
    /// Commands.
    pub inventory: Inventory,
}

impl Record {
    pub(crate) fn file(&self) -> String {
        format!("ix-{}-{}.json", self.version, self.target)
    }

    /// Reads every record in `directory`, in target order.
    pub(crate) fn read_all(directory: &Path) -> Result<Vec<Self>> {
        let mut records = Vec::new();
        for platform in PLATFORMS {
            let suffix = format!("-{}.json", platform.target);
            for path in matching(directory, &suffix)? {
                let record: Self = serde_json::from_slice(&read(&path)?).map_err(|error| {
                    Error::new(Code::Mismatch, format!("{}: {error}", path.display()))
                })?;
                if path.file_name() != Some(record.file().as_ref()) {
                    let message = format!("{} is not the record that it names", path.display());
                    return Err(Error::new(Code::Mismatch, message));
                }
                records.push(record);
            }
        }
        Ok(records)
    }

    /// The archived binary and catalog files, each checked against its recorded digest.
    pub(crate) fn contents(&self, directory: &Path) -> Result<Contents> {
        if !within(&self.archive.file) {
            return Err(Error::new(
                Code::Mismatch,
                "the archive file is not a contained relative path",
            ));
        }
        if self.catalog.len() >= MAX_ARCHIVE_ENTRIES {
            return Err(Error::new(
                Code::Mismatch,
                "the candidate record requests too many catalog files",
            ));
        }
        let mut names = Vec::with_capacity(self.catalog.len() + 1);
        names.push(BINARY.to_owned());
        for file in &self.catalog {
            if !within(&file.file) {
                return Err(Error::new(
                    Code::Mismatch,
                    "a catalog file is not a contained relative path",
                ));
            }
            names.push(format!("{CATALOG}/{}", file.file));
        }
        let path = directory.join(&self.archive.file);
        let archive = read_archive(&path)?;
        let changed = || {
            let message = format!("{} differs from its record", path.display());
            Error::new(Code::Mismatch, message)
        };
        if digest(&archive) != self.archive.sha256 {
            return Err(changed());
        }
        let mut members = unpack(&archive, &names).map_err(Error::storage(&path))?;
        let binary = members.remove(BINARY).ok_or_else(changed)?;
        if digest(&binary) != self.binary_sha256 {
            return Err(changed());
        }
        let mut total = u64::try_from(binary.len()).map_err(|_| {
            Error::new(
                Code::Mismatch,
                "the unpacked archive exceeds the total size limit",
            )
        })?;
        let catalog = self
            .catalog
            .iter()
            .map(|file| {
                let name = format!("{CATALOG}/{}", file.file);
                let bytes = members.remove(&name).ok_or_else(changed)?;
                if digest(&bytes) != file.sha256 {
                    return Err(changed());
                }
                total = checked_total(total, bytes.len())?;
                Ok((name, bytes))
            })
            .collect::<Result<_>>()?;
        Ok(Contents { binary, catalog })
    }
}

fn read_archive(path: &Path) -> Result<Vec<u8>> {
    let path_meta = fs::symlink_metadata(path).map_err(Error::storage(path))?;
    if !path_meta.file_type().is_file() || path_meta.len() > MAX_ARCHIVE_TOTAL {
        return Err(Error::new(
            Code::Mismatch,
            format!("{} is not a bounded regular archive file", path.display()),
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(Error::storage(path))?;
    let opened_meta = file.metadata().map_err(Error::storage(path))?;
    if opened_meta.dev() != path_meta.dev() || opened_meta.ino() != path_meta.ino() {
        return Err(Error::new(
            Code::Mismatch,
            format!("{} changed while opening the archive", path.display()),
        ));
    }
    read_bounded(file, MAX_ARCHIVE_TOTAL).map_err(|error| {
        Error::new(
            Code::Mismatch,
            format!(
                "{} cannot be read within the archive size limit: {error}",
                path.display()
            ),
        )
    })
}

fn checked_total(current: u64, next: usize) -> Result<u64> {
    let next = u64::try_from(next)
        .map_err(|_| Error::new(Code::Mismatch, "the unpacked archive is too large"))?;
    current
        .checked_add(next)
        .filter(|total| *total <= MAX_ARCHIVE_TOTAL)
        .ok_or_else(|| {
            Error::new(
                Code::Mismatch,
                "the unpacked archive exceeds the total size limit",
            )
        })
}

/// What a checked archive holds besides the license.
pub(crate) struct Contents {
    pub(crate) binary: Vec<u8>,
    /// Each catalog file with its path beside the binary.
    pub(crate) catalog: Vec<(String, Vec<u8>)>,
}

/// Whether a relative name has only plain components.
fn within(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    !name.is_empty() && parts.all(|part| matches!(part, Component::Normal(_)))
}

fn matching(directory: &Path, suffix: &str) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in directory.read_dir().map_err(Error::storage(directory))? {
        let entry = entry.map_err(Error::storage(directory))?;
        if entry.file_name().to_string_lossy().ends_with(suffix) {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;

/// The Rust version that a rollback returns to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Previous {
    /// Release tag.
    pub tag: String,
    /// Commit of the tag.
    pub revision: String,
}

/// All platforms of one version, with the npm packages made from the same binaries.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    /// State of the owner's source-availability decision.
    pub source_availability: String,
    /// Supported rollback target.
    pub previous: Previous,
    /// Platforms.
    pub platforms: Vec<Record>,
    /// npm packages, the launcher last.
    pub npm: Vec<Artifact>,
}
