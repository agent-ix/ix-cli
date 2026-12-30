// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Publication of an approved candidate on npmjs.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_trace_rs::implements;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha512};

use crate::archive::git;
use crate::npm::CANDIDATE;
use crate::{Candidate, Code, Error, Record, Result, digest, read, unpack};

/// The scope setting wins over `--registry`, so the registry is given as one.
const REGISTRY: &str = "--@agent-ix:registry=https://registry.npmjs.org/";
/// The last TypeScript version of the package.
const LAST_TYPESCRIPT: Version = Version::new(0, 10, 3);

/// Link to the owner's recorded source-availability decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Decision(String);

impl FromStr for Decision {
    type Err = Error;

    fn from_str(link: &str) -> Result<Self> {
        let named = link
            .strip_prefix("https://")
            .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'));
        if named && !link.contains(|c: char| c.is_whitespace() || c.is_control()) {
            Ok(Self(link.to_owned()))
        } else {
            let message = "the approval must be the https link of the recorded decision";
            Err(Error::new(Code::Approval, message))
        }
    }
}

impl TryFrom<String> for Decision {
    type Error = Error;

    fn try_from(link: String) -> Result<Self> {
        link.parse()
    }
}

impl From<Decision> for String {
    fn from(decision: Decision) -> Self {
        decision.0
    }
}

/// State of the owner's source-availability decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceAvailability {
    /// No decision is recorded, so npm refuses the packages.
    Pending,
    /// The owner approved the publication in this decision.
    Approved(Decision),
}

/// Refuses packages that would not reach every user or that differ from their commit.
#[implements("FR-214-AC-13")]
pub(crate) fn admit(repository: &Path, record: &Record) -> Result<()> {
    let refuse = |message: String| Err(Error::new(Code::Approval, message));
    match Version::parse(&record.version) {
        Ok(version)
            if version.pre.is_empty() && version.build.is_empty() && version > LAST_TYPESCRIPT => {}
        _ => {
            return refuse(format!(
                "{} is not a release above {LAST_TYPESCRIPT}, the last TypeScript version",
                record.version
            ));
        }
    }
    let head = git(repository, &["rev-parse", "HEAD"])?;
    let changed = git(
        repository,
        &["status", "--porcelain", "--untracked-files=no"],
    )?;
    if head.trim_ascii() != record.revision.as_bytes() || !changed.is_empty() {
        return refuse(format!(
            "assemble in a clean checkout of {}, which the launcher comes from",
            record.revision
        ));
    }
    Ok(())
}

/// An npm package of a candidate and whether npmjs has it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Package {
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// npmjs has this version with the same contents.
    pub published: bool,
    file: PathBuf,
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
    version: String,
}

/// Checks every package of an approved candidate and asks npmjs which ones it has.
///
/// The launcher is last. Nothing is uploaded.
///
/// # Errors
/// Refuses a candidate without an approval, a package that differs from the manifest or
/// from the one on npmjs, and a registry that gives no answer.
#[implements("FR-214-AC-14", "FR-057-AC-4")]
pub fn check(directory: &Path, npm: &Path) -> Result<Vec<Package>> {
    // npm would look up a relative name as a package.
    let directory = directory
        .canonicalize()
        .map_err(Error::storage(directory))?;
    let manifest = directory.join(CANDIDATE);
    let candidate: Candidate = serde_json::from_slice(&read(&manifest)?)
        .map_err(|error| Error::new(Code::Mismatch, format!("{}: {error}", manifest.display())))?;
    if candidate.source_availability == SourceAvailability::Pending {
        let message = "the candidate has no approval; assemble it with --approval";
        return Err(Error::new(Code::Approval, message));
    }
    candidate
        .npm
        .iter()
        .map(|artifact| {
            let file = directory.join(&artifact.file);
            let bytes = read(&file)?;
            let differs = || {
                let message = format!("{} differs from {CANDIDATE}", file.display());
                Error::new(Code::Mismatch, message)
            };
            if digest(&bytes) != artifact.sha256 {
                return Err(differs());
            }
            let name = "package/package.json";
            let manifest = unpack(&bytes, &[name].into())
                .map_err(Error::storage(&file))?
                .remove(name)
                .ok_or_else(differs)?;
            let manifest: Manifest = serde_json::from_slice(&manifest).map_err(|_| differs())?;
            let integrity = format!("sha512-{}", STANDARD.encode(Sha512::digest(&bytes)));
            let published = match integrity_on_npmjs(npm, &manifest)? {
                None => false,
                Some(found) if found == integrity => true,
                Some(_) => {
                    let message = format!(
                        "npmjs has other contents for {}@{}; release a new version",
                        manifest.name, manifest.version
                    );
                    return Err(Error::new(Code::Mismatch, message));
                }
            };
            Ok(Package {
                name: manifest.name,
                version: manifest.version,
                published,
                file,
            })
        })
        .collect()
}

/// Stages each package that npmjs lacks under the dist-tag `next`, the launcher last.
///
/// Returns the staged packages. npmjs serves none of them until a maintainer approves
/// it with two-factor authentication.
///
/// # Errors
/// Refuses what [`check`] refuses before the first upload, and stops at a failed upload.
#[implements("FR-214-AC-14")]
pub fn publish(directory: &Path, npm: &Path) -> Result<Vec<Package>> {
    let mut uploaded = Vec::new();
    for package in check(directory, npm)? {
        if package.published {
            continue;
        }
        let status = Command::new(npm)
            .args([
                "stage".as_ref(),
                "publish".as_ref(),
                package.file.as_os_str(),
            ])
            .args(["--access", "public", "--tag", "next"])
            .args(["--provenance=false", REGISTRY])
            .status()
            .map_err(Error::storage(npm))?;
        if !status.success() {
            let message = format!(
                "npm did not stage {}@{}; approve or reject what is staged, then repeat",
                package.name, package.version
            );
            return Err(Error::new(Code::Registry, message));
        }
        uploaded.push(package);
    }
    Ok(uploaded)
}

/// The integrity that npmjs records for this exact version, if it has the version.
fn integrity_on_npmjs(npm: &Path, manifest: &Manifest) -> Result<Option<String>> {
    let exact = format!("{}@{}", manifest.name, manifest.version);
    let args = ["view", &exact, "dist.integrity", "--json", REGISTRY];
    let output = Command::new(npm)
        .args(args.map(OsStr::new))
        .output()
        .map_err(Error::storage(npm))?;
    let answer: Option<serde_json::Value> = serde_json::from_slice(&output.stdout).ok();
    let text = |pointer: &str| answer.as_ref()?.pointer(pointer)?.as_str();
    match (output.status.success(), text("")) {
        (true, Some(integrity)) => Ok(Some(integrity.to_owned())),
        (false, _) if text("/error/code") == Some("E404") => Ok(None),
        _ => {
            let reason = String::from_utf8_lossy(&output.stderr);
            let message = format!("npmjs gave no answer for {exact}: {}", reason.trim());
            Err(Error::new(Code::Registry, message))
        }
    }
}
