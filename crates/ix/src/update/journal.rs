// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable recovery state for self-updates (FR-213).

#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ix_marketplace::GitRevision;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use tempfile::{NamedTempFile, TempDir};

use super::npm;
use super::owner::read_receipt;
use crate::dispatch::VersionReport;
use crate::probe::version_output;

const FORMAT: u32 = 1;
const MAX_JOURNAL_BYTES: u64 = 16 * 1024;
const JOURNAL: &str = ".ix-update-journal.json";
#[cfg(not(unix))]
const LOCK: &str = ".ix-update.lock";
const COPY_PREFIX: &str = ".ix-previous-";
const STAGING_PREFIX: &str = ".ix-restore-";
const VERIFY_LIMIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    PreparingCopy,
    Prepared,
    Installing,
    Verifying,
    Restoring,
    Cleaning,
}

impl Phase {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::PreparingCopy => "preparing_copy",
            Self::Prepared => "prepared",
            Self::Installing => "installing",
            Self::Verifying => "verifying",
            Self::Restoring => "restoring",
            Self::Cleaning => "cleaning",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    format: u32,
    phase: Phase,
    executable: PathBuf,
    copy: PathBuf,
    former_revision: String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum JournalError {
    #[error("another update is running")]
    Busy,
    #[error("update journal at {} cannot be used: {reason}", .path.display())]
    Unreadable { path: PathBuf, reason: String },
    #[error("the recovery copy is missing at {}", .0.display())]
    CopyMissing(PathBuf),
    #[error("update recovery failed at {} ({})", .path.display(), .source.kind())]
    Io { path: PathBuf, source: io::Error },
}

impl JournalError {
    fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    pub(super) fn path(&self) -> Option<&Path> {
        match self {
            Self::Unreadable { path, .. } | Self::Io { path, .. } => Some(path),
            Self::CopyMissing(path) => Some(path),
            Self::Busy => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Inspection {
    pub(super) phase: Phase,
    pub(super) copy: PathBuf,
    pub(super) in_progress: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Recovery {
    FormerRevision,
    VerifiedCandidate,
    RolledBack(GitRevision),
    /// The updater stopped before it could change the executable.
    Unchanged,
    /// Only the cleanup remained, and the installation can't be verified now.
    Finished,
}

/// What the package manager replaces, and the directory with the journal and the copy.
struct Site<'a> {
    target: &'a Path,
    directory: &'a Path,
}

impl<'a> Site<'a> {
    /// npm replaces its whole package directory, so the recovery files stay outside it.
    fn of(executable: &'a Path) -> Result<Self, JournalError> {
        let package = npm::global_package(executable);
        let target = package.unwrap_or(executable);
        // `lib/node_modules` holds the scope directory of the package.
        let levels = if package.is_some() { 2 } else { 1 };
        let directory = target
            .ancestors()
            .nth(levels)
            .ok_or_else(|| JournalError::io(executable, io::ErrorKind::NotFound.into()))?;
        Ok(Self { target, directory })
    }
}

struct UpdateLock {
    file: File,
}

impl Drop for UpdateLock {
    /// Release the lock itself, not only this descriptor.
    ///
    /// A child process that starts at the same time holds a copy of the descriptor
    /// until it runs its program, and that copy would keep the lock.
    fn drop(&mut self) {
        // Closing the descriptor is the fallback.
        let _ = self.file.unlock();
    }
}

impl UpdateLock {
    #[cfg(unix)]
    fn acquire(executable: &Path, _create: bool) -> Result<Self, JournalError> {
        let parent = Site::of(executable)?.directory;
        let file = File::open(parent).map_err(|error| JournalError::io(parent, error))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(JournalError::Busy),
            Err(std::fs::TryLockError::Error(error)) => Err(JournalError::io(parent, error)),
        }
    }

    #[cfg(not(unix))]
    fn acquire(executable: &Path, create: bool) -> Result<Self, JournalError> {
        let path = sidecar(executable, LOCK)?;
        let file = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .map_err(|error| JournalError::io(&path, error))?,
            Ok(_) => {
                return Err(JournalError::Unreadable {
                    path,
                    reason: "lock path is not a regular file".into(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && !create => {
                return Err(JournalError::io(path, error));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(file) => file,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        return Self::acquire(executable, false);
                    }
                    Err(error) => return Err(JournalError::io(path, error)),
                }
            }
            Err(error) => return Err(JournalError::io(path, error)),
        };
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(JournalError::Busy),
            Err(std::fs::TryLockError::Error(error)) => Err(JournalError::io(path, error)),
        }
    }
}

pub(super) struct Transaction {
    journal_path: PathBuf,
    record: Journal,
    _lock: UpdateLock,
}

impl Transaction {
    pub(super) fn begin(
        executable: &Path,
        former_revision: &GitRevision,
    ) -> Result<Self, JournalError> {
        let lock = UpdateLock::acquire(executable, true)?;
        let journal_path = sidecar(executable, JOURNAL)?;
        if fs::symlink_metadata(&journal_path).is_ok() {
            return Err(JournalError::Unreadable {
                path: journal_path,
                reason: "an earlier update journal needs recovery".into(),
            });
        }
        let copy = reserve_copy(executable)?;
        let record = Journal {
            format: FORMAT,
            phase: Phase::PreparingCopy,
            executable: executable.to_owned(),
            copy,
            former_revision: former_revision.as_str().to_owned(),
        };
        if let Err(error) = write_journal(&journal_path, &record) {
            let _ = remove_if_present(&record.copy);
            return Err(error);
        }
        let target = Site::of(executable)?.target;
        copy_synced(target, &record.copy).map_err(|error| JournalError::io(target, error))?;
        sync_parent(&record.copy)?;
        let mut transaction = Self {
            journal_path,
            record,
            _lock: lock,
        };
        transaction.set_phase(Phase::Prepared)?;
        Ok(transaction)
    }

    pub(super) fn set_phase(&mut self, phase: Phase) -> Result<(), JournalError> {
        self.record.phase = phase;
        write_journal(&self.journal_path, &self.record)
    }

    pub(super) fn copy_path(&self) -> &Path {
        &self.record.copy
    }

    /// Remove what the update left, and the journal last.
    pub(super) fn cleanup(mut self) -> Result<(), JournalError> {
        self.set_phase(Phase::Cleaning)?;
        remove_if_present(&self.record.copy)?;
        if let Some(package) = npm::global_package(&self.record.executable) {
            npm::remove_retired(package).map_err(|error| JournalError::io(package, error))?;
            remove_staging(&self.record.executable)?;
        }
        sync_parent(&self.record.copy)?;
        remove_if_present(&self.journal_path)?;
        sync_parent(&self.journal_path)
    }

    /// Remove a copy that can be partial.
    ///
    /// The journal keeps `preparing_copy` until it is removed. A recovery that is
    /// interrupted here is then repeated, and never restores that copy.
    #[implements("FR-213-AC-2")]
    fn discard_preparation(self) -> Result<(), JournalError> {
        remove_if_present(&self.record.copy)?;
        sync_parent(&self.record.copy)?;
        remove_if_present(&self.journal_path)?;
        sync_parent(&self.journal_path)
    }

    pub(super) fn restore(mut self) -> Result<(), JournalError> {
        self.set_phase(Phase::Restoring)?;
        if !usable_copy(&self.record)? {
            return Err(JournalError::CopyMissing(self.record.copy.clone()));
        }
        replace_from_copy(&self.record.copy, &self.record.executable)?;
        self.cleanup()
    }
}

/// Inspect the journal and active-lock state without changing installation files.
pub(super) fn inspect(executable: &Path) -> Result<Option<Inspection>, JournalError> {
    let path = sidecar(executable, JOURNAL)?;
    let Some(record) = read_if_present(&path, executable)? else {
        return Ok(None);
    };
    #[cfg(unix)]
    let in_progress = match UpdateLock::acquire(executable, false) {
        Ok(_) => false,
        Err(JournalError::Busy) => true,
        Err(error) => return Err(error),
    };
    #[cfg(not(unix))]
    let lock_path = sidecar(executable, LOCK)?;
    #[cfg(not(unix))]
    let in_progress = match fs::symlink_metadata(&lock_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(JournalError::io(lock_path, error)),
        Ok(_) => match UpdateLock::acquire(executable, false) {
            Ok(_) => false,
            Err(JournalError::Busy) => true,
            Err(error) => return Err(error),
        },
    };
    Ok(Some(Inspection {
        phase: record.phase,
        copy: record.copy,
        in_progress,
    }))
}

/// Resolve a durable interruption before the caller proves the owner.
pub(super) fn recover(executable: &Path) -> Result<Option<Recovery>, JournalError> {
    let path = sidecar(executable, JOURNAL)?;
    let initial = match read_if_present(&path, executable) {
        Ok(Some(record)) => record,
        Ok(None) => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(not(unix))]
    let lock_path = sidecar(executable, LOCK)?;
    #[cfg(not(unix))]
    if !fs::symlink_metadata(&lock_path).is_ok_and(|metadata| metadata.file_type().is_file()) {
        return Err(JournalError::Unreadable {
            path: lock_path,
            reason: "journal exists without its update lock".into(),
        });
    }
    let lock = match UpdateLock::acquire(executable, false) {
        Ok(lock) => lock,
        Err(JournalError::Busy) => return Err(JournalError::Busy),
        Err(error) => return Err(error),
    };
    let Some(record) = read_if_present(&path, executable)? else {
        drop(lock);
        return Ok(None);
    };
    if record.former_revision != initial.former_revision
        || record.copy != initial.copy
        || record.phase != initial.phase
    {
        return Err(JournalError::Unreadable {
            path,
            reason: "journal changed while recovery acquired the lock".into(),
        });
    }
    let transaction = Transaction {
        journal_path: path,
        record,
        _lock: lock,
    };

    let present = present(executable);
    let is_former = present
        .as_ref()
        .is_some_and(|present| present.revision == transaction.record.former_revision);
    if transaction.record.phase == Phase::PreparingCopy {
        // The updater had not touched the executable, and the copy can be partial.
        transaction.discard_preparation()?;
        return Ok(Some(if is_former {
            Recovery::FormerRevision
        } else {
            Recovery::Unchanged
        }));
    }
    if is_former {
        transaction.cleanup()?;
        return Ok(Some(Recovery::FormerRevision));
    }
    if present.is_some_and(|present| present.verified) {
        transaction.cleanup()?;
        return Ok(Some(Recovery::VerifiedCandidate));
    }
    if transaction.record.phase == Phase::Cleaning {
        // The installation was already verified or restored, and the copy can be incomplete.
        transaction.cleanup()?;
        return Ok(Some(Recovery::Finished));
    }
    if !usable_copy(&transaction.record)? {
        return Err(JournalError::CopyMissing(transaction.record.copy.clone()));
    }
    let former = GitRevision::try_new(&transaction.record.former_revision).map_err(|error| {
        JournalError::Unreadable {
            path: transaction.journal_path.clone(),
            reason: error.to_string(),
        }
    })?;
    transaction.restore()?;
    Ok(Some(Recovery::RolledBack(former)))
}

/// An installation that starts.
struct Present {
    revision: String,
    /// Whether the files of its owner agree with it.
    verified: bool,
}

fn present(executable: &Path) -> Option<Present> {
    if npm::global_package(executable).is_some() {
        let install = npm::verify(executable, VERIFY_LIMIT).ok()?;
        return Some(Present {
            revision: install.revision.as_str().to_owned(),
            verified: true,
        });
    }
    let output = version_output(executable, &["version", "--json"], VERIFY_LIMIT).ok()?;
    let report: VersionReport = serde_json::from_str(&output).ok()?;
    GitRevision::try_new(&report.revision).ok()?;
    let revision = report.revision.into_owned();
    let receipt = executable
        .parent()
        .and_then(Path::parent)
        .and_then(|root| read_receipt(root).ok());
    Some(Present {
        verified: receipt
            .is_some_and(|receipt| receipt.pin.is_none() && receipt.revision.as_str() == revision),
        revision,
    })
}

fn read_if_present(path: &Path, executable: &Path) -> Result<Option<Journal>, JournalError> {
    let bytes = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {
            if metadata.len() > MAX_JOURNAL_BYTES {
                return Err(JournalError::Unreadable {
                    path: path.to_owned(),
                    reason: "journal is too large".into(),
                });
            }
            let mut bytes = Vec::new();
            File::open(path)
                .and_then(|file| file.take(MAX_JOURNAL_BYTES + 1).read_to_end(&mut bytes))
                .map_err(|error| JournalError::io(path, error))?;
            if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_JOURNAL_BYTES {
                return Err(JournalError::Unreadable {
                    path: path.to_owned(),
                    reason: "journal is too large".into(),
                });
            }
            bytes
        }
        Ok(_) => {
            return Err(JournalError::Unreadable {
                path: path.to_owned(),
                reason: "journal is not a regular file".into(),
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(JournalError::io(path, error)),
    };
    let record: Journal =
        serde_json::from_slice(&bytes).map_err(|error| JournalError::Unreadable {
            path: path.to_owned(),
            reason: error.to_string(),
        })?;
    validate(path, executable, &record)?;
    Ok(Some(record))
}

fn validate(path: &Path, executable: &Path, record: &Journal) -> Result<(), JournalError> {
    let invalid = |reason: &str| JournalError::Unreadable {
        path: path.to_owned(),
        reason: reason.into(),
    };
    if record.format != FORMAT {
        return Err(invalid("unknown journal format"));
    }
    if !record.executable.is_absolute()
        || !record.copy.is_absolute()
        || record.executable != executable
    {
        return Err(invalid("journal names another executable"));
    }
    if GitRevision::try_new(&record.former_revision).is_err() {
        return Err(invalid("journal has an invalid former revision"));
    }
    if record.copy.parent() != Some(Site::of(executable)?.directory)
        || !record
            .copy
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(COPY_PREFIX))
    {
        return Err(invalid(
            "journal recovery copy is outside the update directory",
        ));
    }
    Ok(())
}

fn write_journal(path: &Path, record: &Journal) -> Result<(), JournalError> {
    let parent = path.parent().ok_or_else(|| JournalError::Unreadable {
        path: path.to_owned(),
        reason: "journal has no parent directory".into(),
    })?;
    let mut temporary =
        NamedTempFile::new_in(parent).map_err(|error| JournalError::io(path, error))?;
    serde_json::to_writer(&mut temporary, record).map_err(|error| JournalError::Unreadable {
        path: path.to_owned(),
        reason: error.to_string(),
    })?;
    temporary
        .flush()
        .map_err(|error| JournalError::io(path, error))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| JournalError::io(path, error))?;
    temporary
        .persist(path)
        .map_err(|error| JournalError::io(path, error.error))?;
    sync_parent(path)
}

fn reserve_copy(executable: &Path) -> Result<PathBuf, JournalError> {
    let Site { target, directory } = Site::of(executable)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(COPY_PREFIX);
    let path = if target.is_dir() {
        builder.tempdir_in(directory).map(TempDir::keep)
    } else {
        builder
            .tempfile_in(directory)
            .and_then(|backup| Ok(backup.keep()?.1))
    }
    .map_err(|error| JournalError::io(directory, error))?;
    sync_parent(&path)?;
    Ok(path)
}

/// Copy a file or a directory tree and make its contents durable.
fn copy_synced(source: &Path, target: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(source)?.file_type();
    if kind.is_dir() {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_synced(&entry.path(), &target.join(entry.file_name()))?;
        }
        fs::set_permissions(target, fs::metadata(source)?.permissions())?;
    } else if kind.is_file() {
        fs::copy(source, target)?;
    } else {
        return Err(io::ErrorKind::Unsupported.into());
    }
    File::open(target)?.sync_all()
}

fn replace_from_copy(copy: &Path, executable: &Path) -> Result<(), JournalError> {
    if let Some(package) = npm::global_package(executable) {
        return replace_package(copy, package, Site::of(executable)?.directory)
            .map_err(|error| JournalError::io(package, error));
    }
    let parent = executable
        .parent()
        .ok_or_else(|| JournalError::io(executable, io::ErrorKind::NotFound.into()))?;
    let replacement =
        NamedTempFile::new_in(parent).map_err(|error| JournalError::io(executable, error))?;
    fs::copy(copy, replacement.path()).map_err(|error| JournalError::io(copy, error))?;
    File::open(replacement.path())
        .and_then(|file| file.sync_all())
        .map_err(|error| JournalError::io(copy, error))?;
    replacement
        .persist(executable)
        .map_err(|error| JournalError::io(copy, error.error))?;
    sync_parent(executable)
}

/// Put a copy of the package directory in place. `copy` stays until the caller removes it.
fn replace_package(copy: &Path, package: &Path, directory: &Path) -> io::Result<()> {
    let staging = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(directory)?;
    let restored = staging.path().join("restored");
    copy_synced(copy, &restored)?;
    if let Some(scope) = package.parent() {
        fs::create_dir_all(scope)?;
    }
    match fs::rename(package, staging.path().join("rejected")) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => fs::rename(&restored, package)?,
    }
    npm::restore_link(package)?;
    File::open(directory)?.sync_all()
}

/// Remove the staging directories of restores that were stopped.
fn remove_staging(executable: &Path) -> Result<(), JournalError> {
    let directory = Site::of(executable)?.directory;
    let failed = |error| JournalError::io(directory, error);
    for entry in fs::read_dir(directory).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGING_PREFIX))
        {
            remove_if_present(&entry.path())?;
        }
    }
    Ok(())
}

fn sidecar(executable: &Path, name: &str) -> Result<PathBuf, JournalError> {
    Ok(Site::of(executable)?.directory.join(name))
}

/// Whether the copy is still there and of the kind that the update made.
fn usable_copy(record: &Journal) -> Result<bool, JournalError> {
    let package = npm::global_package(&record.executable).is_some();
    match fs::symlink_metadata(&record.copy) {
        Ok(metadata) if package => Ok(metadata.is_dir()),
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(JournalError::io(&record.copy, error)),
    }
}

fn remove_if_present(path: &Path) -> Result<(), JournalError> {
    let removed = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        _ => fs::remove_file(path),
    };
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(JournalError::io(path, error)),
    }
}

fn sync_parent(path: &Path) -> Result<(), JournalError> {
    let parent = path
        .parent()
        .ok_or_else(|| JournalError::io(path, io::ErrorKind::NotFound.into()))?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| JournalError::io(parent, error))
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
