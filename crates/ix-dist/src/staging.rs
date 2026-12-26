// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Side-by-side installation. A root holds each binary under `revisions/<revision>` and
//! one link, `bin/ix`, that selects the active one.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;

use crate::preflight::{admit_switch, incompatible};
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
    fs::create_dir_all(&revisions).map_err(Error::storage(&revisions))?;
    let directory = revisions.join(&record.revision);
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
        let binary = stage.path().join(BINARY);
        fs::write(&binary, &contents.binary).map_err(Error::storage(&binary))?;
        for (name, bytes) in &contents.catalog {
            let path = stage.path().join(name);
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
        fs::write(stage.path().join(RECORD), json).map_err(Error::storage(stage.path()))?;
        fs::rename(stage.path(), &directory).map_err(Error::storage(&directory))?;
    }
    activate(root, &record.revision)?;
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
    activate(root, revision)
}

fn activate(root: &Path, revision: &str) -> Result<()> {
    // Serialize staging operations independently of operator publications.
    let directory = root.join("bin");
    fs::create_dir_all(&directory).map_err(Error::storage(&directory))?;
    let selector = fs::File::open(&directory).map_err(Error::storage(&directory))?;
    selector.try_lock().map_err(incompatible)?;
    let link = root.join("bin").join(BINARY);
    let relative = |revision: &str| Path::new("../revisions").join(revision).join(BINARY);
    let guard = match fs::read_link(&link) {
        Ok(current) => {
            let active = revision_of_link(&current)?;
            if active == revision {
                return Ok(());
            }
            Some(admit_switch(
                &root.join("revisions").join(active).join(BINARY),
                &root.join("revisions").join(revision).join(BINARY),
            )?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if fs::symlink_metadata(&link).is_ok() {
                return Err(incompatible("the active selector changed during preflight"));
            }
            None
        }
        Err(error) => return Err(Error::storage(&link)(error)),
    };
    let stage = tempfile::tempdir_in(root).map_err(Error::storage(root))?;
    let staged = stage.path().join(BINARY);
    symlink(relative(revision), &staged).map_err(Error::storage(&staged))?;
    if let Some(proof) = &guard {
        proof.confirm().map_err(incompatible)?;
    }
    fs::rename(&staged, &link).map_err(Error::storage(&link))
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
