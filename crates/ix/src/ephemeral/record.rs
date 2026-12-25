// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Ownership records of the clusters that this command made (FR-185).

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

/// Prefix of every cluster name that this command chooses.
pub(super) const PREFIX: &str = "ix-e2e-";

/// What cleanup needs to delete one cluster.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) name: String,
    /// Resolved address of the Docker daemon.
    pub(super) endpoint: String,
    /// Identity that the daemon reported.
    pub(super) daemon: String,
    /// Image of the cluster's node, known when deletion starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) node_image: Option<String>,
}

/// A record whose lock this process holds.
pub(super) struct Claim {
    pub(super) record: Record,
    directory: PathBuf,
    _lock: File,
}

impl Claim {
    /// Private kubeconfig of the cluster.
    pub(super) fn kubeconfig(&self) -> PathBuf {
        self.directory.join("kubeconfig")
    }

    /// Keep the node image, which a later cleanup needs after the cluster is gone.
    pub(super) fn keep_node_image(&mut self, image: String) -> io::Result<()> {
        self.record.node_image = Some(image);
        write(&self.directory, &self.record)
    }

    /// Forget a cluster of which nothing is left.
    pub(super) fn release(&self) -> io::Result<()> {
        fs::remove_file(self.directory.join("record.json"))?;
        // Without a record the rest has no meaning, and nothing reads it.
        let _ = fs::remove_dir_all(&self.directory);
        Ok(())
    }
}

/// Replace the record in one step, so that a crash never leaves half of it.
fn write(directory: &Path, record: &Record) -> io::Result<()> {
    let next = directory.join("record.next");
    fs::write(&next, serde_json::to_vec(record)?)?;
    fs::rename(next, directory.join("record.json"))
}

fn lock(directory: &Path) -> io::Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("owner.lock"))?;
    file.try_lock()
        .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
    Ok(file)
}

/// Record a cluster before anything creates it.
pub(super) fn reserve(root: &Path, record: Record) -> io::Result<Claim> {
    let directory = root.join(&record.name);
    fs::create_dir_all(root)?;
    fs::create_dir(&directory)?;
    let held = lock(&directory)?;
    write(&directory, &record)?;
    Ok(Claim {
        record,
        directory,
        _lock: held,
    })
}

/// Records that no running process owns.
#[implements("FR-185-AC-4")]
pub(super) fn orphans(root: &Path) -> io::Result<Vec<Claim>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut claims = Vec::new();
    for entry in entries {
        let directory = entry?.path();
        let Ok(bytes) = fs::read(directory.join("record.json")) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<Record>(&bytes) else {
            continue;
        };
        let named = directory
            .file_name()
            .is_some_and(|name| name == record.name.as_str());
        if !named || !record.name.starts_with(PREFIX) {
            continue;
        }
        if let Ok(held) = lock(&directory) {
            claims.push(Claim {
                record,
                directory,
                _lock: held,
            });
        }
    }
    Ok(claims)
}
