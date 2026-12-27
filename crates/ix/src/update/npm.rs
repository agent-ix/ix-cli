// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The global npm installation of the running binary and its updates (FR-205).

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_cli_kit::self_update::SelfUpdateError;
use ix_marketplace::GitRevision;
use ix_programs::find_program;
use ix_trace_rs::implements;
use semver::Version;
use serde::Deserialize;
use sha1::{Digest as _, Sha1};

use super::install::Rejection;
use super::owner::{Unconfirmed, read_text};
use crate::config::process_env;
use crate::dispatch::VersionReport;
use crate::probe::{ProbeError, version_output_with};

const PACKAGE: &str = "@agent-ix/ix";
/// The scope's registry wins over `--registry` in npm, so the scope is set.
const REGISTRY: &str = "--@agent-ix:registry=https://registry.npmjs.org/";
const LAUNCHER: &str = "bin/ix.js";
/// Characters of the hash in the name that npm gives to a path that it moves aside.
const RETIRED_HASH: usize = 8;

/// A global `@agent-ix/ix` whose platform package holds the running binary.
#[derive(Debug)]
pub(crate) struct NpmInstall {
    /// Canonical path of the running binary.
    pub(super) executable: PathBuf,
    /// Prefix with `bin/ix` and `lib/node_modules`.
    pub(crate) prefix: PathBuf,
    /// Version of the binary and of both packages.
    pub(super) version: Version,
    /// Commit of the binary.
    pub(super) revision: GitRevision,
}

// npm owns this file and adds members.
#[derive(Deserialize)]
struct Manifest {
    name: String,
    version: String,
}

impl Manifest {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_str(&read_text(path).ok()?).ok()
    }
}

fn platform_package() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("@agent-ix/ix-linux-x64"),
        ("linux", "aarch64") => Some("@agent-ix/ix-linux-arm64"),
        ("macos", "x86_64") => Some("@agent-ix/ix-darwin-x64"),
        ("macos", "aarch64") => Some("@agent-ix/ix-darwin-arm64"),
        _ => None,
    }
}

/// Return the directory of the global `@agent-ix/ix` around `executable`.
///
/// This compares names only. npm replaces this directory as a whole.
pub(super) fn global_package(executable: &Path) -> Option<&Path> {
    let package = executable.ancestors().nth(5)?;
    let expected = package
        .join("node_modules")
        .join(platform_package()?)
        .join("bin/ix");
    (package.ends_with(Path::new("lib/node_modules").join(PACKAGE)) && executable == expected)
        .then_some(package)
}

/// Prove that npm's global `@agent-ix/ix` owns the canonical `executable`.
#[implements("FR-205-AC-3", "FR-139-AC-1")]
pub(super) fn prove(
    executable: &Path,
    version: &str,
    revision: GitRevision,
) -> Result<NpmInstall, Unconfirmed> {
    let package = global_package(executable).ok_or(Unconfirmed::NpmPath)?;
    let platform = platform_package().ok_or(Unconfirmed::NpmPath)?;
    let prefix = package.ancestors().nth(4).ok_or(Unconfirmed::NpmPath)?;
    global_link(package, prefix)?;
    for (name, directory) in [
        (PACKAGE, package.to_owned()),
        (platform, package.join("node_modules").join(platform)),
    ] {
        let path = directory.join("package.json");
        if !Manifest::read(&path)
            .is_some_and(|manifest| manifest.name == name && manifest.version == version)
        {
            return Err(Unconfirmed::NpmManifest(path));
        }
    }
    Ok(NpmInstall {
        executable: executable.to_owned(),
        prefix: prefix.to_owned(),
        version: Version::parse(version).map_err(|_| Unconfirmed::BuildVersion)?,
        revision,
    })
}

/// The link that npm makes to the launcher of a global package. A project copy has none.
fn global_link(package: &Path, prefix: &Path) -> Result<PathBuf, Unconfirmed> {
    let link = prefix.join("bin/ix");
    if fs::canonicalize(&link).ok() == Some(package.join(LAUNCHER)) {
        Ok(link)
    } else {
        Err(Unconfirmed::NpmLink(link))
    }
}

/// Verify a complete installation through the command that the operator starts.
///
/// The launcher can fail although the binary runs, for example with an old Node.js.
#[implements("FR-205-AC-8")]
pub(super) fn verify(executable: &Path, limit: Duration) -> Result<NpmInstall, Rejection> {
    let missing = || Rejection::Receipt(Unconfirmed::NpmPath);
    let package = global_package(executable).ok_or_else(missing)?;
    let prefix = package.ancestors().nth(4).ok_or_else(missing)?;
    let link = global_link(package, prefix).map_err(Rejection::Receipt)?;
    let output = version_output_with(&link, &["version", "--json"], limit, |command| {
        command.env("PATH", search_path(prefix));
    })
    .map_err(Rejection::Probe)?;
    let report: VersionReport = serde_json::from_str(&output).map_err(|_| Rejection::Report)?;
    let revision = GitRevision::try_new(&report.revision).map_err(|_| Rejection::Report)?;
    prove(executable, &report.version, revision).map_err(Rejection::Receipt)
}

/// Remove the former package and link that a stopped npm moved aside.
///
/// npm uses the same names again and fails if it finds a directory there. Other
/// entries stay, because the operator can have files in both places.
#[implements("FR-205-AC-8")]
pub(super) fn remove_retired(package: &Path) -> io::Result<()> {
    if let Some(former) = retired(package)
        && fs::symlink_metadata(&former).is_ok_and(|metadata| metadata.is_dir())
    {
        fs::remove_dir_all(former)?;
    }
    let link = package
        .ancestors()
        .nth(4)
        .and_then(|prefix| retired(&prefix.join("bin/ix")));
    if let Some(link) = link
        && fs::symlink_metadata(&link).is_ok_and(|metadata| metadata.is_symlink())
        && fs::canonicalize(&link).ok() == Some(package.join(LAUNCHER))
    {
        fs::remove_file(link)?;
    }
    Ok(())
}

/// The path to which npm moves `path` aside. This is `retirePath` of `@npmcli/arborist`.
fn retired(path: &Path) -> Option<PathBuf> {
    let hash: String = STANDARD
        .encode(Sha1::digest(path.to_str()?))
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(RETIRED_HASH)
        .collect();
    let name = path.file_name()?.to_str()?;
    Some(path.with_file_name(format!(".{name}-{hash}")))
}

/// Restore the link to the launcher of `package` if npm left it missing or elsewhere.
pub(super) fn restore_link(package: &Path) -> io::Result<()> {
    let launcher = package.join(LAUNCHER);
    let Some(prefix) = package.ancestors().nth(4) else {
        return Ok(());
    };
    let link = prefix.join("bin/ix");
    if fs::canonicalize(&link).ok().as_ref() == Some(&launcher) {
        return Ok(());
    }
    match fs::remove_file(&link) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        Path::new("../lib/node_modules")
            .join(PACKAGE)
            .join(LAUNCHER),
        link,
    )?;
    Ok(())
}

impl NpmInstall {
    /// Read the version that npmjs offers now.
    #[implements("FR-205-AC-3")]
    pub(super) fn latest(&self, limit: Duration) -> Result<Version, ProbeError> {
        let npm = self
            .npm()
            .ok_or(ProbeError::Start(io::ErrorKind::NotFound))?;
        let package = format!("{PACKAGE}@latest");
        let args = ["view", &package, "version", REGISTRY];
        let output = version_output_with(&npm, &args, limit, |command| {
            command.env("PATH", search_path(&self.prefix));
        })?;
        Version::parse(output.trim()).map_err(|_| ProbeError::Output)
    }

    /// Install exactly `version` into the prefix that holds the running binary.
    #[implements("FR-205-AC-3")]
    pub(super) fn install(&self, version: &Version) -> Result<(), SelfUpdateError> {
        const ACTION: &str = "running npm install to update";
        const PROGRAM: &str = "npm";
        let spawn = |source| SelfUpdateError::Spawn {
            action: ACTION,
            program: PROGRAM,
            source,
        };
        let npm = self
            .npm()
            .ok_or_else(|| spawn(io::ErrorKind::NotFound.into()))?;
        let status = Command::new(npm)
            .args(["install", "--global", "--prefix"])
            .arg(&self.prefix)
            // Without its platform package the launcher starts nothing.
            .args(["--include=optional", "--no-audit", "--no-fund", REGISTRY])
            .arg(format!("{PACKAGE}@{version}"))
            .current_dir(&self.prefix)
            .env("PATH", search_path(&self.prefix))
            .status()
            .map_err(spawn)?;
        if status.success() {
            Ok(())
        } else {
            Err(SelfUpdateError::Failed {
                action: ACTION,
                program: PROGRAM,
                status: status.to_string(),
            })
        }
    }

    /// Command that installs `version` over this installation.
    pub(super) fn command(&self, version: &Version) -> String {
        exact_command(&self.prefix, &version.to_string())
    }

    /// The npm of this prefix, or else the first one of the operator.
    fn npm(&self) -> Option<PathBuf> {
        find_program("npm", &search_path(&self.prefix))
    }
}

/// The programs of `prefix`, then the absolute `PATH` entries.
fn search_path(prefix: &Path) -> OsString {
    let path = process_env("PATH").unwrap_or_default();
    let entries = std::env::split_paths(&path).filter(|entry| entry.is_absolute());
    std::env::join_paths([prefix.join("bin")].into_iter().chain(entries)).unwrap_or_default()
}

/// Command that installs the version now in the global package around `executable`.
pub(super) fn reinstall_command(executable: &Path) -> Option<String> {
    let package = global_package(executable)?;
    let version = Manifest::read(&package.join("package.json"))?.version;
    Some(exact_command(package.ancestors().nth(4)?, &version))
}

fn exact_command(prefix: &Path, version: &str) -> String {
    let prefix = prefix.to_string_lossy();
    let prefix = shlex::try_quote(&prefix).unwrap_or_else(|_| "<prefix>".into());
    format!("npm install -g --prefix {prefix} {REGISTRY} {PACKAGE}@{version}")
}

/// Command that replaces an npm copy that `ix` can't update.
pub(super) fn install_command() -> String {
    format!("npm install -g {PACKAGE}@latest")
}
