// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! What a candidate was built from and what it contains.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::release::SourceAvailability;
use crate::{Code, Error, Result, digest, read, unpack};

/// Name of the binary in an archive.
pub(crate) const BINARY: &str = "ix";
/// Directory beside the binary where `ix` reads the catalog that it carries (FR-187).
pub(crate) const CATALOG: &str = "ix-catalog";
/// Index of a catalog, without which `ix` ignores the directory.
pub(crate) const INDEX: &str = "ix-index.json";

/// Directory of the catalog where `ix` finds the modules that Quire validates against (FR-187).
pub(crate) const SPECIFICATIONS: &str = "spec-modules";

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

/// The Rust targets that a candidate can hold, in the order of the documentation.
#[must_use]
pub fn targets() -> [&'static str; 4] {
    PLATFORMS.map(|platform| platform.target)
}

impl Platform {
    /// The platform that runs this tool, and so the binary that it asks.
    pub(crate) fn host() -> Result<Self> {
        use std::env::consts::{ARCH, OS};
        PLATFORMS
            .into_iter()
            .find(|platform| platform.os == OS && platform.arch == ARCH)
            .ok_or_else(|| Error::new(Code::Platform, format!("{OS}/{ARCH} has no candidate")))
    }

    /// The platform as a module release names it.
    pub(crate) fn module_platform(self) -> String {
        format!("{}/{}", self.os, self.arch)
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
        let stem = stem(&self.version, &self.target, !self.catalog.is_empty());
        format!("{stem}.json")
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
        let path = directory.join(&self.archive.file);
        let archive = read(&path)?;
        let changed = || {
            let message = format!("{} differs from its record", path.display());
            Error::new(Code::Mismatch, message)
        };
        if digest(&archive) != self.archive.sha256 {
            return Err(changed());
        }
        // A record is read from disk, so its names must stay within the catalog.
        if !self.catalog.iter().all(|file| within(&file.file)) {
            return Err(changed());
        }
        let beside: Vec<_> = self
            .catalog
            .iter()
            .map(|file| (format!("{CATALOG}/{}", file.file), &file.sha256))
            .collect();
        let names = beside.iter().map(|(name, _)| name.as_str());
        let wanted = names.chain([BINARY]).collect();
        let mut members = unpack(&archive, &wanted).map_err(Error::storage(&path))?;
        let mut member = |name: &str, sha256: &str| {
            members
                .remove(name)
                .filter(|bytes| digest(bytes) == sha256)
                .ok_or_else(changed)
        };
        let binary = member(BINARY, &self.binary_sha256)?;
        let catalog = beside
            .into_iter()
            .map(|(name, sha256)| {
                let bytes = member(&name, sha256)?;
                Ok((name, bytes))
            })
            .collect::<Result<_>>()?;
        Ok(Contents { binary, catalog })
    }
}

/// File name of an archive and its record without the extension. The two downloads of
/// one platform differ, so one release can hold both.
#[implements("FR-214-AC-16")]
pub(crate) fn stem(version: &str, target: &str, standard: bool) -> String {
    let name = if standard { "ix-standard" } else { "ix" };
    format!("{name}-{version}-{target}")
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

/// The release before a candidate.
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
    pub source_availability: SourceAvailability,
    /// Release before this one.
    pub previous: Previous,
    /// Platforms.
    pub platforms: Vec<Record>,
    /// npm packages, the launcher last.
    pub npm: Vec<Artifact>,
}
