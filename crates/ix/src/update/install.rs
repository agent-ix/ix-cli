// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cargo delegation with verification and restore of the previous binary (FR-140, FR-141).

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ix_cli_kit::Outcome;
use ix_cli_kit::self_update::{
    InstallSource, SelfUpdateConfig, SelfUpdateError, SelfUpdateOpts, SelfUpdateReport,
    run_for_source,
};
use ix_marketplace::GitRevision;
use ix_marketplace::execution::Deferral;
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
    #[error("Could not prepare the update ({}). The installed IX is unchanged.", .0.kind())]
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
        copies: Vec<PathBuf>,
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
            Self::RestoreFailed { copies, .. } => Some(
                copies
                    .iter()
                    .map(|copy| copy.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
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
    "FR-140-AC-7",
    "FR-141-AC-5",
    "FR-141-AC-6",
    "FR-141-AC-7",
    "FR-047-AC-13"
)]
pub(crate) fn install(install: &CargoInstall) -> Result<GitRevision, UpdateError> {
    // The private copy must be removed or restored even if the operator interrupts Cargo.
    let _deferral = Deferral::start().map_err(UpdateError::Backup)?;
    let previous = PreviousInstall::capture(install).map_err(UpdateError::Backup)?;
    let updated = run_for_source(&KIT, &SelfUpdateOpts::default(), InstallSource::Cargo);
    let reason = match updated {
        Ok(_) => match verify(install) {
            Ok(revision) => return Ok(revision),
            Err(reason) => reason,
        },
        Err(error) if previous.matches(install).unwrap_or(false) => {
            return Err(UpdateError::Manager(error));
        }
        Err(_) => Rejection::Manager,
    };
    Err(rollback_error(install, previous, reason))
}

struct PreviousInstall {
    executable: TempPath,
    receipt: TempPath,
}

impl PreviousInstall {
    fn capture(install: &CargoInstall) -> io::Result<Self> {
        let receipt = install.root.join(".crates.toml");
        Ok(Self {
            executable: keep_copy(&install.executable)?,
            receipt: keep_copy(&receipt)?,
        })
    }

    fn matches(&self, install: &CargoInstall) -> io::Result<bool> {
        Ok(same_contents(&self.executable, &install.executable)?
            && same_contents(&self.receipt, &install.root.join(".crates.toml"))?)
    }

    fn restore(self, install: &CargoInstall) -> Result<(), (Vec<PathBuf>, io::Error)> {
        let receipt = self.receipt.persist(install.root.join(".crates.toml"));
        let executable = self.executable.persist(&install.executable);
        let mut copies = Vec::new();
        let mut first_error = None;
        for result in [receipt, executable] {
            if let Err(error) = result {
                match error.path.keep() {
                    Ok(copy) => copies.push(copy),
                    Err(keep_error) => {
                        copies.push(keep_error.path.to_path_buf());
                        // Preserve the only recovery copy even if the filesystem refuses to
                        // clear tempfile's cleanup marker.
                        std::mem::forget(keep_error.path);
                    }
                }
                if first_error.is_none() {
                    first_error = Some(error.error);
                }
            }
        }
        match first_error {
            Some(error) => Err((copies, error)),
            None => Ok(()),
        }
    }
}

fn rollback_error(
    install: &CargoInstall,
    previous: PreviousInstall,
    reason: Rejection,
) -> UpdateError {
    match previous.restore(install) {
        Ok(()) => UpdateError::RolledBack {
            reason,
            previous: install.revision.clone(),
        },
        Err((copies, source)) => UpdateError::RestoreFailed {
            reason,
            copies,
            source,
        },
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

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;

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
    Ok(fs::read(left)? == fs::read(right)?)
}
