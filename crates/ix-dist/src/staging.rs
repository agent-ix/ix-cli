// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Side-by-side installation. A root holds each binary under `revisions/<revision>` and
//! one link, `bin/ix`, that selects the active one.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;

use crate::preflight::{admit_switch, incompatible, installed as installed_record};
use ix_trace_rs::implements;

use crate::archive::identity;
use crate::record::{BINARY, Platform};
use crate::{Code, Error, Record, Result, digest, read};

pub(super) const RECORD: &str = "record.json";

/// Installs this platform's binary from `candidate` into `root` and activates it.
///
/// # Errors
/// Refuses bytes or an identity that differ from the record, and a binary that cannot
/// use the current state.
#[implements(
    "FR-214-AC-3",
    "FR-214-AC-4",
    "FR-214-AC-5",
    "FR-214-AC-8",
    "FR-057-AC-2"
)]
pub fn install(candidate: &Path, root: &Path) -> Result<Record> {
    let host = Platform::host()?;
    let mut records = Record::read_all(candidate)?;
    records.retain(|record| record.target == host.target);
    let [record] = records.as_slice() else {
        let message = format!("found {} archives for {}", records.len(), host.target);
        return Err(Error::new(Code::Platform, message));
    };
    if !valid_revision(&record.revision) {
        return Err(incompatible("invalid candidate revision"));
    }
    let contents = record.contents(candidate)?;

    let revisions = root.join("revisions");
    ensure_owned_directory(root)?;
    ensure_owned_directory(&revisions)?;
    let directory = revisions.join(&record.revision);
    let mut temporary = None;
    if directory.exists() {
        let record_path = directory.join(RECORD);
        let installed_record: Record =
            serde_json::from_slice(&read(&record_path)?).map_err(|error| {
                Error::new(
                    Code::Mismatch,
                    format!("{}: {error}", record_path.display()),
                )
            })?;
        let installed = directory.join(BINARY);
        let present = |(name, bytes): &(String, Vec<u8>)| {
            read(&directory.join(name)).is_ok_and(|found| found == *bytes)
        };
        if installed_record != *record
            || digest(&read(&installed)?) != record.binary_sha256
            || !contents.catalog.iter().all(present)
        {
            let message = format!("{} is another build of this revision", installed.display());
            return Err(Error::new(Code::Mismatch, message));
        }
    } else {
        let stage = tempfile::tempdir_in(&revisions).map_err(Error::storage(&revisions))?;
        let pending = stage.path().join(&record.revision);
        fs::create_dir(&pending).map_err(Error::storage(&pending))?;
        let binary = pending.join(BINARY);
        fs::write(&binary, &contents.binary).map_err(Error::storage(&binary))?;
        for (name, bytes) in &contents.catalog {
            let path = pending.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(Error::storage(parent))?;
            }
            fs::write(&path, bytes).map_err(Error::storage(&path))?;
        }
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))
            .map_err(Error::storage(&binary))?;
        let found = identity(&binary)?;
        if (&found.version, &found.revision, &found.state_formats)
            != (&record.version, &record.revision, &record.state_formats)
            || found.source_state != "clean"
        {
            return Err(incompatible(
                "the staged host disagrees with its recorded identity or state formats",
            ));
        }
        let json = serde_json::to_vec_pretty(record)
            .map_err(|error| Error::new(Code::Storage, error.to_string()))?;
        fs::write(pending.join(RECORD), json).map_err(Error::storage(&pending))?;
        temporary = Some(stage);
    }
    activate(root, &record.revision, temporary.as_ref(), true)?;
    Ok(record.clone())
}

/// Activates a revision that is already in `root`.
///
/// # Errors
/// Refuses an absent revision and a binary that cannot use the current state.
#[implements("FR-214-AC-4", "FR-214-AC-5", "FR-057-AC-2")]
pub fn rollback(root: &Path, revision: &str) -> Result<()> {
    if !valid_revision(revision) || !root.join("revisions").join(revision).join(BINARY).is_file() {
        let message = format!("{revision} is not installed in {}", root.display());
        return Err(Error::new(Code::Storage, message));
    }
    activate(root, revision, None, false)
}

fn activate(
    root: &Path,
    revision: &str,
    pending: Option<&tempfile::TempDir>,
    first_install_allowed: bool,
) -> Result<()> {
    // Serialize staging operations independently of operator publications.
    let directory = root.join("bin");
    ensure_owned_directory(&directory)?;
    let link = root.join("bin").join(BINARY);
    let relative = |revision: &str| Path::new("../revisions").join(revision).join(BINARY);
    let installed = root.join("revisions").join(revision);
    let incoming = pending.map(|stage| stage.path().join(revision));
    let binary = incoming.as_deref().unwrap_or(&installed).join(BINARY);
    let (current, expected_selector) = match fs::read_link(&link) {
        Ok(current) => {
            let active = revision_of_link(&current)?;
            if active == revision {
                if pending.is_some() {
                    return Err(incompatible("the selected revision is missing"));
                }
                installed_record(&binary)?;
                return Ok(());
            }
            (Some(current.clone()), Some(current))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !first_install_allowed {
                return Err(incompatible("native rollback requires an active revision"));
            }
            // A revision can already be published if a prior first install stopped before
            // its selector rename. The requested target was fully verified above, so an
            // absent selector remains a first-install activation even when orphan revisions
            // are present; managed state compatibility is still checked by admit_switch.
            (None, None)
        }
        Err(error) => return Err(Error::storage(&link)(error)),
    };
    let previous = current.as_ref().map(|link| directory.join(link));
    let proof = admit_switch(root, previous.as_deref(), &binary)?;
    // Take the operator lock first. If an operator root aliases bin,
    // the nonblocking selector acquisition refuses instead of deadlocking.
    let selector = fs::File::open(&directory).map_err(Error::storage(&directory))?;
    selector.try_lock().map_err(incompatible)?;
    let stage = tempfile::tempdir_in(root).map_err(Error::storage(root))?;
    let staged = stage.path().join(BINARY);
    symlink(relative(revision), &staged).map_err(Error::storage(&staged))?;
    proof.confirm()?;
    confirm_selector(&link, expected_selector.as_deref())?;
    if let Some(incoming) = incoming {
        fs::rename(&incoming, &installed).map_err(Error::storage(&installed))?;
    }
    fs::rename(&staged, &link).map_err(Error::storage(&link))
}

/// Creates a staging directory and refuses a file or symlink at its boundary.
fn ensure_owned_directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(Error::storage(path))?;
    let metadata = fs::symlink_metadata(path).map_err(Error::storage(path))?;
    if metadata.file_type().is_dir() {
        Ok(())
    } else {
        Err(Error::new(
            Code::Storage,
            format!("{} is not an owned directory", path.display()),
        ))
    }
}

fn confirm_selector(link: &Path, current: Option<&Path>) -> Result<()> {
    match (current, fs::read_link(link)) {
        (Some(expected), Ok(now)) if now == expected => Ok(()),
        (None, Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(incompatible("the active selector changed during preflight")),
    }
}

/// Reads the relative link shape that `activate` itself emits.
fn revision_of_link(current: &Path) -> Result<&str> {
    current
        .strip_prefix("../revisions")
        .ok()
        .and_then(Path::parent)
        .and_then(Path::to_str)
        .filter(|revision| {
            current == Path::new("../revisions").join(revision).join(BINARY)
                && valid_revision(revision)
        })
        .ok_or_else(|| incompatible("the active link does not select an installed revision"))
}

pub(super) fn valid_revision(revision: &str) -> bool {
    revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ix_trace_rs::trace;

    #[test]
    #[trace("FR-214-AC-11")]
    fn an_appearing_replaced_or_removed_selector_invalidates_the_proof() -> Result<()> {
        let root = tempfile::tempdir().map_err(Error::storage(Path::new(".")))?;
        let link = root.path().join(BINARY);
        let selected = Path::new("../revisions")
            .join(crate::preflight::READER)
            .join(BINARY);
        confirm_selector(&link, None)?;
        symlink(&selected, &link).map_err(Error::storage(&link))?;
        assert!(confirm_selector(&link, None).is_err());
        confirm_selector(&link, Some(&selected))?;
        fs::remove_file(&link).map_err(Error::storage(&link))?;
        assert!(confirm_selector(&link, Some(&selected)).is_err());
        symlink("../revisions/other/ix", &link).map_err(Error::storage(&link))?;
        assert!(confirm_selector(&link, Some(&selected)).is_err());
        Ok(())
    }
}
