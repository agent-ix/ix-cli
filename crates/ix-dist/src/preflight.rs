// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Proof for the rollback window, from the exact two builds and the operator root.

use std::collections::BTreeMap;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{RollbackGuard, rollback_guard};
use ix_trace_rs::implements;
#[cfg(test)]
use ix_trace_rs::trace;

use crate::archive::Identity;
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
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IDENTITY_BYTES: u64 = 1024 * 1024;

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
    let report = candidate_identity(binary)?;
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

/// Runs an identity query with an isolated home and a fixed deadline.
pub(super) fn candidate_identity(binary: &Path) -> Result<Identity> {
    let home = tempfile::tempdir().map_err(Error::storage(binary))?;
    let mut command = Command::new(binary);
    command
        .args(["version", "--json"])
        .env_clear()
        .env("HOME", home.path())
        .env("IX_CONFIG_ROOT", home.path().join("config"))
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let output = run_bounded_output(command, PROBE_TIMEOUT, MAX_IDENTITY_BYTES)
        .map_err(|error| incompatible(format!("{} identity query: {error}", binary.display())))?;
    serde_json::from_slice(&output).map_err(incompatible)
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
#[trace("FR-214-AC-11")]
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
pub(super) fn admit_switch(previous: Option<&Path>, target: &Path) -> Result<Switch> {
    let root = operator_root()?;
    let guard = rollback_guard(&root).map_err(incompatible)?;
    let target_record = installed(target)?;
    let Some(current) = previous else {
        // The first installation at this location can still adopt a prior operator root.
        if !guard.is_empty() {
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

fn probe(binary: &Path) -> Result<()> {
    for args in STATE_READS {
        let mut command = Command::new(binary);
        command
            .args(args)
            .env("IX_UPDATE_CHECK", "false")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        run_bounded(command, PROBE_TIMEOUT).map_err(|error| {
            incompatible(format!(
                "{} ix {}: {error}",
                binary.display(),
                args.join(" ")
            ))
        })?;
    }
    Ok(())
}

fn run_bounded(mut command: Command, timeout: Duration) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    let status = wait_bounded(&mut child, timeout)?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "candidate exited with {status}"
        )))
    }
}

fn run_bounded_output(mut command: Command, timeout: Duration, limit: u64) -> io::Result<Vec<u8>> {
    command.stdout(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdout = child.stdout.take().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::BrokenPipe,
            "candidate output was not captured",
        )
    })?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut limited = (&mut stdout).take(limit.saturating_add(1));
        limited.read_to_end(&mut bytes)?;
        drop(limited);
        if u64::try_from(bytes.len()).is_ok_and(|length| length > limit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "candidate identity output exceeds the size limit",
            ));
        }
        Ok(bytes)
    });
    let status = wait_bounded(&mut child, timeout);
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let output = reader
        .join()
        .map_err(|_| io::Error::other("candidate output reader panicked"))??;
    let status = status?;
    if status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("candidate exited with {status}")))
    }
}

fn wait_bounded(child: &mut Child, timeout: Duration) -> io::Result<ExitStatus> {
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if began.elapsed() < timeout => {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "candidate probe timed out",
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
    }
}

#[cfg(test)]
#[path = "preflight_tests.rs"]
mod tests;
