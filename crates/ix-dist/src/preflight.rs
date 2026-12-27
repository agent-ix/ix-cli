// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Proof for the rollback window, from the exact two builds and the operator root.

use std::collections::BTreeMap;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{RollbackGuard, rollback_guard};
use ix_trace_rs::implements;

use crate::archive::identity;
use crate::record::Platform;
use crate::staging::RECORD;
use crate::{Code, Error, Record, Result, digest, read};

/// Commands that read persisted state and change none.
const STATE_READS: [&[&str]; 4] = [
    &["config", "doctor"],
    &["marketplace", "list"],
    &["modules"],
    &["modules", "authority"],
];

pub(super) fn incompatible(error: impl std::fmt::Display) -> Error {
    Error::new(
        Code::Incompatible,
        format!("rollback_incompatible: {error}"),
    )
}

/// This is the only supported rollback reader. It predates format reporting.
pub(crate) const READER: &str = "c012d02de7b8696d8886e9439b9b6e83f3d8943f";

fn pinned_formats() -> BTreeMap<String, u8> {
    BTreeMap::from([
        ("catalog-sources".to_owned(), 1),
        ("module-generations".to_owned(), 1),
        ("module-authority".to_owned(), 1),
        ("tunnel-exposures".to_owned(), 1),
    ])
}

/// The release owner builds the staging tool from the candidate's clean source.
#[implements("FR-214-AC-11", "FR-057-AC-2")]
fn supported(record: &Record) -> Result<BTreeMap<String, u8>> {
    let writer = ix_marketplace::STATE_FORMATS
        .into_iter()
        .chain([("tunnel-exposures", ix_tunnel::STATE_VERSION)])
        .map(|(key, value)| (key.to_owned(), value))
        .collect::<BTreeMap<_, _>>();
    // The v0 reader did not issue a map. Its audited ceiling must not grow
    // automatically when any writer in this workspace advances its format.
    let expected = pinned_formats();
    if record.revision == READER && record.version == "0.1.0" && record.state_formats.is_empty() {
        return Ok(expected);
    }
    if env!("IX_DIST_SOURCE_STATE") == "clean"
        && record.revision == env!("IX_DIST_SOURCE_REVISION")
        && record.version == env!("IX_DIST_HOST_VERSION")
        && record.state_formats == writer
        && writer == expected
    {
        return Ok(expected);
    }
    Err(incompatible(
        "the revision or declared formats are outside the pinned window",
    ))
}

fn bound_record(binary: &Path) -> Result<Record> {
    let path = binary.with_file_name(RECORD);
    let record: Record =
        serde_json::from_slice(&read(&path).map_err(incompatible)?).map_err(incompatible)?;
    if !crate::staging::valid_revision(&record.revision)
        || binary.parent().and_then(Path::file_name) != Some(record.revision.as_ref())
        || record.target != Platform::host()?.target
        || digest(&read(binary).map_err(incompatible)?) != record.binary_sha256
    {
        return Err(incompatible(
            "the installed binary does not match its revision record",
        ));
    }
    Ok(record)
}

pub(super) fn installed(binary: &Path) -> Result<Record> {
    let record = bound_record(binary)?;
    let ceiling = pinned_formats();
    if record
        .state_formats
        .iter()
        .any(|(name, version)| ceiling.get(name).is_none_or(|maximum| version > maximum))
    {
        return Err(incompatible(
            "declared state formats exceed the pinned rollback reader",
        ));
    }
    let report = identity(binary).map_err(incompatible)?;
    if report.version != record.version
        || report.revision != record.revision
        || report.source_state != "clean"
        || report.state_formats != record.state_formats
    {
        return Err(incompatible(
            "the installed binary disagrees with its identity or formats",
        ));
    }
    Ok(record)
}

/// Keep the identity of *both* probed releases along with the publication exclusion.
pub(super) struct Switch {
    guard: RollbackGuard,
    current: Option<(PathBuf, Record)>,
    target: (PathBuf, Record),
}

impl Switch {
    #[implements("FR-214-AC-11")]
    pub(super) fn confirm(&self) -> Result<()> {
        for (path, earlier) in self.current.iter().chain([&self.target]) {
            confirm_record(path, earlier)?;
        }
        self.guard.confirm().map_err(incompatible)
    }
}

fn confirm_record(path: &Path, earlier: &Record) -> Result<()> {
    if &bound_record(path)? != earlier {
        return Err(incompatible(
            "the installed identity changed during preflight",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ix_trace_rs::trace("FR-214-AC-11")]
fn publication_rejects_a_replaced_binary_or_record()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let directory = root.path().join(READER);
    std::fs::create_dir(&directory)?;
    let binary = directory.join("ix");
    let record = directory.join(RECORD);
    let earlier: Record = serde_json::from_value(serde_json::json!({
        "revision": READER, "version": "0.1.0", "target": Platform::host()?.target,
        "license": "AGPL-3.0-or-later",
        "inputs": { "cargo_lock_sha256": "", "git_sources": [] },
        "binary_sha256": digest(b"original"), "archive": { "file": "ix", "sha256": "" },
        "state_formats": {}, "inventory": { "standard": [], "optional": [] }
    }))?;
    std::fs::write(&record, serde_json::to_vec(&earlier)?)?;
    std::fs::write(&binary, b"original")?;
    let operator = root.path().join("operator");
    let proof = Switch {
        guard: rollback_guard(&operator)?,
        current: None,
        target: (binary.clone(), earlier.clone()),
    };
    proof.confirm()?;
    std::fs::create_dir(&operator)?;
    assert!(proof.confirm().is_err());
    std::fs::write(&binary, b"replacement")?;
    assert!(confirm_record(&binary, &earlier).is_err());
    std::fs::write(&binary, b"original")?;
    let mut changed = earlier.clone();
    changed
        .state_formats
        .insert("module-generations".to_owned(), 0);
    std::fs::write(&record, serde_json::to_vec(&changed)?)?;
    assert!(confirm_record(&binary, &earlier).is_err());
    Ok(())
}

fn operator_root() -> Result<PathBuf> {
    let cwd = std::env::current_dir().map_err(incompatible)?;
    let roots = ConfigRoots::resolve(&cwd, None, false, &|name: &str| std::env::var_os(name))
        .map_err(incompatible)?;
    Ok(roots.user().to_owned())
}

/// Acquire the operator's publication guard before probing and retain it through rename.
#[implements(
    "FR-214-AC-4",
    "FR-214-AC-5",
    "FR-214-AC-9",
    "FR-214-AC-10",
    "FR-214-AC-11",
    "FR-057-AC-2"
)]
pub(super) fn admit_switch(
    install_root: &Path,
    previous: Option<&Path>,
    target: &Path,
) -> Result<Switch> {
    let root = operator_root()?;
    let guard = rollback_guard(&root).map_err(incompatible)?;
    let target_record = installed(target)?;
    let Some(current) = previous else {
        // A fresh root may accept its first candidate. A root with retained revisions
        // has prior switch history even when its active selector is missing.
        if !guard.is_empty() || has_retained_revisions(install_root)? {
            supported(&target_record)?;
            probe(target)?;
        }
        return Ok(Switch {
            guard,
            current: None,
            target: (target.to_owned(), target_record),
        });
    };
    let current_record = installed(current)?;
    let written = supported(&current_record)?;
    let allowed = supported(&target_record)?;
    for (name, version) in written {
        if allowed
            .get(&name)
            .is_none_or(|supported| *supported < version)
        {
            return Err(incompatible(format!(
                "the target cannot read version {version} of {name}"
            )));
        }
    }
    probe(current)?;
    probe(target)?;
    Ok(Switch {
        guard,
        current: Some((current.to_owned(), current_record)),
        target: (target.to_owned(), target_record),
    })
}

fn has_retained_revisions(root: &Path) -> Result<bool> {
    let revisions = root.join("revisions");
    let entries = match std::fs::read_dir(&revisions) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(Error::storage(&revisions)(error)),
    };
    for entry in entries {
        let entry = entry.map_err(Error::storage(&revisions))?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(crate::staging::valid_revision)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn probe(binary: &Path) -> Result<()> {
    for args in STATE_READS {
        let result = Command::new(binary)
            .args(args)
            .env("IX_UPDATE_CHECK", "false")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(incompatible)?;
        if !result.success() {
            return Err(incompatible(format!(
                "{} fails ix {}",
                binary.display(),
                args.join(" ")
            )));
        }
    }
    Ok(())
}
