// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cargo delegation with verification and restore of the previous binary (FR-140, FR-141).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) use super::journal::Recovery;
use super::journal::{self, JournalError, Phase, Transaction};
use super::owner::{CargoInstall, REPOSITORY, Unconfirmed, read_receipt};
use crate::dispatch::VersionReport;
use crate::probe::{ProbeError, version_output};
use ix_cli_kit::Outcome;
use ix_cli_kit::self_update::{
    InstallSource, SelfUpdateConfig, SelfUpdateError, SelfUpdateOpts, SelfUpdateReport,
    run_for_source,
};
use ix_marketplace::GitRevision;
use ix_marketplace::execution::Deferral;
use ix_trace_rs::implements;
use ix_ui::{DiagnosticFields, Record, Severity};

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
    #[error("an earlier update was interrupted before it was verified")]
    Interrupted,
}

/// A refused or failed update.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UpdateError {
    #[error("An update needs the network. The installed IX is unchanged.")]
    Offline,
    #[error("Could not prepare the update ({}). The installed IX is unchanged.", .0.kind())]
    Backup(io::Error),
    #[error("Could not print the path of the recovery copy ({}). The installed IX is unchanged.", .0.kind())]
    Announce(io::Error),
    #[error("Cargo could not update IX. The installed IX is unchanged. {0}")]
    Manager(#[source] SelfUpdateError),
    #[error("The update was rejected and the previous IX is restored: {reason}.")]
    RolledBack {
        reason: Rejection,
        previous: GitRevision,
    },
    #[error("Could not restore the previous IX from {copy}: {source}")]
    Restore {
        #[source]
        source: JournalError,
        copy: PathBuf,
    },
    #[error(transparent)]
    Recovery(#[from] JournalError),
}

impl UpdateError {
    pub(crate) const fn kind(&self) -> &'static str {
        match self {
            Self::Offline => "update_offline",
            Self::Backup(_) | Self::Announce(_) | Self::Manager(_) => "update_failed",
            Self::Restore { .. } => "update_restore_failed",
            Self::Recovery(JournalError::Busy) => "update_in_progress",
            Self::Recovery(_) => "update_interrupted",
            Self::RolledBack { .. } => "update_rolled_back",
        }
    }

    pub(crate) const fn outcome(&self) -> Outcome {
        match self {
            Self::Offline | Self::Recovery(JournalError::Busy) => Outcome::Refused,
            Self::Backup(_)
            | Self::Announce(_)
            | Self::Manager(_)
            | Self::Restore { .. }
            | Self::RolledBack { .. }
            | Self::Recovery(_) => Outcome::Internal,
        }
    }

    pub(crate) fn with_record<T>(
        &self,
        severity: Severity,
        write: impl FnOnce(Record<'_>) -> T,
    ) -> T {
        let message = self.to_string();
        let copy = match self {
            Self::Recovery(error) => error.path().map(|path| path.display().to_string()),
            Self::Restore { copy, .. } => Some(copy.display().to_string()),
            _ => None,
        };
        let remedy = match self {
            Self::Offline => "Run `ix update` without `--offline`.".to_owned(),
            Self::Backup(_) => "Make Cargo's `bin` directory writable.".to_owned(),
            Self::Announce(_) => {
                "Run `ix update` where its standard output can be written.".to_owned()
            }
            Self::Manager(_) => "Run `ix doctor update`, then retry.".to_owned(),
            Self::RolledBack { previous, .. } => reinstall_command(previous),
            Self::Recovery(JournalError::Busy) => {
                "Wait for the active self-update to finish, then retry.".to_owned()
            }
            Self::Restore { .. } | Self::Recovery(JournalError::CopyMissing(_)) => {
                "Restore the named recovery copy before retrying.".to_owned()
            }
            Self::Recovery(_) => "Inspect the named update journal before retrying.".to_owned(),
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
///
/// `announce` reports the recovery copy before Cargo starts. If it fails, then Cargo
/// does not start.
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
    "FR-047-AC-13",
    "FR-213-AC-7",
    "FR-213-AC-8"
)]
pub(crate) fn install(
    install: &CargoInstall,
    announce: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<GitRevision, UpdateError> {
    // The private copy must be removed or restored even if the operator interrupts Cargo.
    let _deferral = Deferral::start().map_err(UpdateError::Backup)?;
    let mut transaction =
        Transaction::begin(&install.executable, &install.revision).map_err(preparation_error)?;
    if let Err(error) = announce(transaction.copy_path()) {
        transaction.cleanup()?;
        return Err(UpdateError::Announce(error));
    }
    transaction
        .set_phase(Phase::Installing)
        .map_err(preparation_error)?;
    let updated = run_for_source(&KIT, &SelfUpdateOpts::default(), InstallSource::Cargo);
    match updated {
        Ok(_) => {
            if let Err(error) = transaction.set_phase(Phase::Verifying) {
                let copy = transaction.copy_path().to_owned();
                return match transaction.restore() {
                    Err(source) => Err(UpdateError::Restore { source, copy }),
                    Ok(()) => Err(preparation_error(error)),
                };
            }
            match verify(install) {
                Ok(revision) => {
                    transaction.cleanup()?;
                    Ok(revision)
                }
                Err(reason) => {
                    let copy = transaction.copy_path().to_owned();
                    transaction
                        .restore()
                        .map_err(|source| UpdateError::Restore { source, copy })?;
                    Err(UpdateError::RolledBack {
                        reason,
                        previous: install.revision.clone(),
                    })
                }
            }
        }
        Err(error)
            if same_contents(transaction.copy_path(), &install.executable).unwrap_or(false) =>
        {
            transaction.cleanup()?;
            Err(UpdateError::Manager(error))
        }
        Err(_) => {
            let copy = transaction.copy_path().to_owned();
            transaction
                .restore()
                .map_err(|source| UpdateError::Restore { source, copy })?;
            Err(UpdateError::RolledBack {
                reason: Rejection::Manager,
                previous: install.revision.clone(),
            })
        }
    }
}

fn preparation_error(error: JournalError) -> UpdateError {
    match error {
        JournalError::Io { source, .. } => UpdateError::Backup(source),
        error => UpdateError::Recovery(error),
    }
}

pub(crate) fn inspect_recovery(
    executable: &Path,
) -> Result<Option<journal::Inspection>, UpdateError> {
    Ok(journal::inspect(executable)?)
}

pub(crate) fn recover_before_owner_proof(
    executable: &Path,
) -> Result<Option<Recovery>, UpdateError> {
    let inspection = journal::inspect(executable)?;
    match (inspection, journal::recover(executable)) {
        (Some(inspection), Err(error))
            if inspection.phase == Phase::Restoring && error.path().is_some() =>
        {
            Err(UpdateError::Restore {
                source: error,
                copy: inspection.copy,
            })
        }
        (_, Ok(recovery)) => Ok(recovery),
        (_, Err(error)) => Err(UpdateError::Recovery(error)),
    }
}

pub(crate) fn inspect_current() -> Result<Option<journal::Inspection>, UpdateError> {
    let executable = std::env::current_exe().map_err(UpdateError::Backup)?;
    inspect_recovery(&executable)
}

pub(crate) fn recover_current() -> Result<Option<Recovery>, UpdateError> {
    let executable = std::env::current_exe().map_err(UpdateError::Backup)?;
    recover_before_owner_proof(&executable)
}

fn same_contents(left: &Path, right: &Path) -> io::Result<bool> {
    if fs::metadata(left)?.len() != fs::metadata(right)?.len() {
        return Ok(false);
    }
    Ok(fs::read(left)? == fs::read(right)?)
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
