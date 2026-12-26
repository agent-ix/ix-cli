// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Side-by-side installation. A root holds each binary under `revisions/<revision>` and
//! one link, `bin/ix`, that selects the active one.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ix_trace_rs::implements;

use crate::archive::identity;
use crate::record::{BINARY, Platform};
use crate::{Code, Error, Record, Result, digest, read};

const RECORD: &str = "record.json";

/// Commands that read persisted state and change none.
const STATE_READS: [&[&str]; 4] = [
    &["config", "doctor"],
    &["marketplace", "list"],
    &["modules"],
    &["modules", "authority"],
];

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
        if (&found.version, &found.revision) != (&record.version, &record.revision) {
            let message = "the binary reports another version or revision than its record";
            return Err(Error::new(Code::Mismatch, message));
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
    if !root.join("revisions").join(revision).join(BINARY).is_file() {
        let message = format!("{revision} is not installed in {}", root.display());
        return Err(Error::new(Code::Storage, message));
    }
    activate(root, revision)
}

fn activate(root: &Path, revision: &str) -> Result<()> {
    let link = root.join("bin").join(BINARY);
    let relative = |revision: &str| Path::new("../revisions").join(revision).join(BINARY);
    match fs::read_link(&link) {
        Ok(current) if current == relative(revision) => return Ok(()),
        Ok(current) => {
            let current = root.join("bin").join(current);
            admit_switch(
                &current,
                &root.join("revisions").join(revision).join(BINARY),
            )?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::storage(&link)(error)),
    }
    let directory = root.join("bin");
    fs::create_dir_all(&directory).map_err(Error::storage(&directory))?;
    let stage = tempfile::tempdir_in(root).map_err(Error::storage(root))?;
    let staged = stage.path().join(BINARY);
    symlink(relative(revision), &staged).map_err(Error::storage(&staged))?;
    fs::rename(&staged, &link).map_err(Error::storage(&link))
}

/// Refuses a target that would lose state that the active binary can use.
fn admit_switch(current: &Path, target: &Path) -> Result<()> {
    let formats = |binary: &Path| -> Result<_> {
        let path: PathBuf = binary.with_file_name(RECORD);
        let record: Record = serde_json::from_slice(&read(&path)?)
            .map_err(|error| Error::new(Code::Mismatch, format!("{}: {error}", path.display())))?;
        Ok(record.state_formats)
    };
    let (written, supported) = (formats(current)?, formats(target)?);
    // A binary that reports no formats is judged by its reads alone.
    if !supported.is_empty() {
        for (name, version) in &written {
            if supported
                .get(name)
                .is_none_or(|supported| supported < version)
            {
                let message = format!("the target does not support version {version} of {name}");
                return Err(Error::new(Code::Incompatible, message));
            }
        }
    }
    for args in STATE_READS {
        if reads(current, args)? && !reads(target, args)? {
            let message = format!("the target fails `ix {}`", args.join(" "));
            return Err(Error::new(Code::Incompatible, message));
        }
    }
    Ok(())
}

/// Runs a state read with the operator's own environment and working directory.
fn reads(binary: &Path, args: &[&str]) -> Result<bool> {
    let status = Command::new(binary)
        .args(args)
        .env("IX_UPDATE_CHECK", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(Error::storage(binary))?;
    Ok(status.success())
}
