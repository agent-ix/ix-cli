// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cargo delegation with verification and restore of the previous binary (FR-140, FR-141).

use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ix_cli_kit::Outcome;
use ix_cli_kit::self_update::{
    InstallSource, SelfUpdateConfig, SelfUpdateError, SelfUpdateOpts, SelfUpdateReport,
    run_for_source,
};
use ix_marketplace::GitRevision;
use ix_trace_rs::implements;
use ix_ui::{DiagnosticFields, Record, Severity};
use tempfile::TempPath;

use super::owner::{CargoInstall, REPOSITORY, Unconfirmed, read_receipt};
use crate::dispatch::VersionReport;
use crate::probe::{ProbeError, version_output};

pub(crate) const RELEASES: &str = "https://github.com/agent-ix/ix-cli/releases";
const VERIFY_LIMIT: Duration = Duration::from_secs(10);

const KIT: SelfUpdateConfig = SelfUpdateConfig {
    // The host never selects the kit's npm channel or its manual report.
    npm_package: "",
    cargo_git: REPOSITORY,
    releases_url: RELEASES,
    update_command: "ix update",
};

/// Why a replacement binary was rejected.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Rejection {
    #[error("Cargo failed after it changed the binary")]
    Manager,
    #[error("{0}")]
    Receipt(Unconfirmed),
    #[error("Cargo recorded a pinned source")]
    Pinned,
    #[error("the new binary failed its version check: {0}")]
    Probe(ProbeError),
    #[error("the new binary returned no version report")]
    Report,
    #[error("the new binary reports another commit than Cargo's receipt")]
    Revision,
}

/// A refused or failed update.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UpdateError {
    #[error("An update needs the network. The installed IX is unchanged.")]
    Offline,
    #[error("Could not keep a copy of the installed IX ({}). It is unchanged.", .0.kind())]
    Backup(io::Error),
    #[error("Cargo could not update IX. The installed IX is unchanged. {0}")]
    Manager(#[source] SelfUpdateError),
    #[error("The update was rejected and the previous IX is restored: {reason}.")]
    RolledBack {
        reason: Rejection,
        previous: GitRevision,
    },
    #[error("The update was rejected ({reason}), and the previous IX could not be restored ({}).", .source.kind())]
    RestoreFailed {
        reason: Rejection,
        copy: PathBuf,
        source: io::Error,
    },
}

impl UpdateError {
    pub(crate) const fn kind(&self) -> &'static str {
        match self {
            Self::Offline => "update_offline",
            Self::Backup(_) | Self::Manager(_) => "update_failed",
            Self::RolledBack { .. } => "update_rolled_back",
            Self::RestoreFailed { .. } => "update_restore_failed",
        }
    }

    pub(crate) const fn outcome(&self) -> Outcome {
        match self {
            Self::Offline => Outcome::Refused,
            Self::Backup(_)
            | Self::Manager(_)
            | Self::RolledBack { .. }
            | Self::RestoreFailed { .. } => Outcome::Internal,
        }
    }

    pub(crate) fn with_record<T>(
        &self,
        severity: Severity,
        write: impl FnOnce(Record<'_>) -> T,
    ) -> T {
        let message = self.to_string();
        let copy = match self {
            Self::RestoreFailed { copy, .. } => Some(copy.display().to_string()),
            _ => None,
        };
        let remedy = match self {
            Self::Offline => "Run `ix update` without `--offline`.".to_owned(),
            Self::Backup(_) => "Make Cargo's `bin` directory writable.".to_owned(),
            Self::Manager(_) => "Run `ix doctor update`, then retry.".to_owned(),
            Self::RolledBack { previous, .. } => reinstall_command(previous),
            Self::RestoreFailed { .. } => {
                "Move the kept copy over the installed `ix` executable.".to_owned()
            }
        };
        write(Record {
            severity,
            ..Record::error(self.kind(), &message).with_fields(DiagnosticFields {
                subject: Some("update"),
                path: copy.as_deref(),
                remedy: Some(&remedy),
                ..DiagnosticFields::default()
            })
        })
    }
}

/// Command that installs the current default branch over any installation.
pub(crate) fn install_command() -> String {
    format!("cargo install --git {REPOSITORY} --locked --force ix")
}

/// Command that installs one commit and records it as a pin.
pub(crate) fn reinstall_command(revision: &GitRevision) -> String {
    format!(
        "cargo install --git {REPOSITORY} --rev {} --locked --force ix",
        revision.as_str()
    )
}

/// Ask the kit how the Cargo channel tracks its source.
#[implements("FR-140-AC-2")]
pub(crate) fn check() -> Result<SelfUpdateReport, UpdateError> {
    let options = SelfUpdateOpts {
        check: true,
        registry: None,
    };
    run_for_source(&KIT, &options, InstallSource::Cargo).map_err(UpdateError::Manager)
}

/// Update through Cargo and return the verified commit.
#[implements(
    "FR-140-AC-3",
    "FR-140-AC-5",
    "FR-141-AC-1",
    "FR-141-AC-2",
    "FR-141-AC-3",
    "FR-141-AC-5",
    "FR-047-AC-13"
)]
pub(crate) fn install(install: &CargoInstall) -> Result<GitRevision, UpdateError> {
    let previous = keep_copy(&install.executable).map_err(UpdateError::Backup)?;
    let updated = run_for_source(&KIT, &SelfUpdateOpts::default(), InstallSource::Cargo);
    let reason = match updated {
        Ok(_) => match verify(install) {
            Ok(revision) => return Ok(revision),
            Err(reason) => reason,
        },
        Err(error) if same_contents(&previous, &install.executable).unwrap_or(false) => {
            return Err(UpdateError::Manager(error));
        }
        Err(_) => Rejection::Manager,
    };
    match previous.persist(&install.executable) {
        Ok(()) => Err(UpdateError::RolledBack {
            reason,
            previous: install.revision.clone(),
        }),
        Err(error) => {
            let copy = error.path.to_path_buf();
            // Losing the only working copy would be worse than leaving a file behind.
            let _ = error.path.keep();
            Err(UpdateError::RestoreFailed {
                reason,
                copy,
                source: error.error,
            })
        }
    }
}

fn keep_copy(executable: &Path) -> io::Result<TempPath> {
    let directory = executable.parent().ok_or(io::ErrorKind::NotFound)?;
    // The write handle closes here, because an open one prevents execution after a restore.
    let copy = tempfile::Builder::new()
        .prefix(".ix-previous-")
        .tempfile_in(directory)?
        .into_temp_path();
    fs::copy(executable, &copy)?;
    File::open(&copy)?.sync_all()?;
    Ok(copy)
}

fn verify(install: &CargoInstall) -> Result<GitRevision, Rejection> {
    let receipt = read_receipt(&install.root).map_err(Rejection::Receipt)?;
    if receipt.pin.is_some() {
        return Err(Rejection::Pinned);
    }
    let output = version_output(&install.executable, &["version", "--json"], VERIFY_LIMIT)
        .map_err(Rejection::Probe)?;
    let report: VersionReport = serde_json::from_str(&output).map_err(|_| Rejection::Report)?;
    if report.revision != receipt.revision.as_str() {
        return Err(Rejection::Revision);
    }
    Ok(receipt.revision)
}

fn same_contents(left: &Path, right: &Path) -> io::Result<bool> {
    if fs::metadata(left)?.len() != fs::metadata(right)?.len() {
        return Ok(false);
    }
    let mut left = BufReader::new(File::open(left)?).bytes();
    let mut right = BufReader::new(File::open(right)?).bytes();
    loop {
        match (left.next().transpose()?, right.next().transpose()?) {
            (None, None) => return Ok(true),
            (left, right) if left == right => {}
            _ => return Ok(false),
        }
    }
}
