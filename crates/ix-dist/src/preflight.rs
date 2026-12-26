// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Proof for the rollback window, from the exact two builds and the operator root.

use std::collections::BTreeMap;

use std::path::Path;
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
    let expected = BTreeMap::from([
        ("catalog-sources".to_owned(), 1),
        ("module-generations".to_owned(), 1),
        ("module-authority".to_owned(), 1),
        ("tunnel-exposures".to_owned(), 1),
    ]);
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

fn installed(binary: &Path) -> Result<Record> {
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

/// Acquire the operator's publication guard before probing and retain it through rename.
#[implements(
    "FR-214-AC-4",
    "FR-214-AC-5",
    "FR-214-AC-9",
    "FR-214-AC-10",
    "FR-214-AC-11",
    "FR-057-AC-2"
)]
pub(super) fn admit_switch(current: &Path, target: &Path) -> Result<RollbackGuard> {
    let cwd = std::env::current_dir().map_err(incompatible)?;
    let roots = ConfigRoots::resolve(&cwd, None, false, &|name: &str| std::env::var_os(name))
        .map_err(incompatible)?;
    let guard = rollback_guard(roots.user()).map_err(incompatible)?;
    let written = supported(&installed(current)?)?;
    let allowed = supported(&installed(target)?)?;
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
    for args in STATE_READS {
        for binary in [current, target] {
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
    }
    Ok(guard)
}
