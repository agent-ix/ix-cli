// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Restore the supported previous binary over an installed candidate (FR-182).

use std::fs::{self, Permissions};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use ix_trace_rs::implements;

use crate::candidate::{Record, Refusal, Version, file_digest, output};

pub(crate) struct Request<'a> {
    pub(crate) install: &'a Path,
    pub(crate) previous: &'a Path,
    pub(crate) config_root: &'a Path,
}

/// Replace the candidate only after the previous binary has read the current state.
///
/// `environment` prepares each probe; the operator command passes its own environment.
#[implements("FR-182-AC-1", "FR-182-AC-2", "FR-182-AC-3", "FR-057-AC-2")]
pub(crate) fn restore(
    record: &Record,
    request: &Request<'_>,
    environment: &dyn Fn(&mut Command),
) -> Result<(), Refusal> {
    let installed = request
        .install
        .canonicalize()
        .map_err(Refusal::io(request.install))?;
    if file_digest(&installed)? != record.binary_sha256 {
        return Err(Refusal::NotCandidate(installed.display().to_string()));
    }
    let directory = installed
        .parent()
        .ok_or_else(|| Refusal::NotCandidate(installed.display().to_string()))?;

    // Probe the staged copy, so that the bytes that were checked are the bytes installed.
    let bytes = fs::read(request.previous).map_err(Refusal::io(request.previous))?;
    let mut staged = tempfile::Builder::new()
        .prefix(".ix-rollback-")
        .tempfile_in(directory)
        .map_err(Refusal::io(directory))?;
    staged
        .write_all(&bytes)
        .and_then(|()| {
            staged
                .as_file()
                .set_permissions(Permissions::from_mode(0o755))
        })
        .map_err(Refusal::io(directory))?;
    // Closing the file first lets the system execute it.
    let staged = staged.into_temp_path();

    let version = Version::clean(&staged)?;
    if version.revision != record.previous.revision {
        return Err(Refusal::WrongPrevious {
            found: version.revision,
            supported: record.previous.revision.clone(),
        });
    }

    let mut probes: Vec<&[&str]> = vec![&["config", "doctor"]];
    if request.config_root.join("module-lifecycle").exists() {
        probes.push(&["modules", "--json"]);
        probes.push(&["modules", "authority", "--json"]);
    }
    for probe in probes {
        let mut command = Command::new(&staged);
        environment(&mut command);
        command
            .arg("--config-root")
            .arg(request.config_root)
            .args(probe);
        let result = output(command)?;
        if !result.status.success() {
            return Err(Refusal::Incompatible {
                command: probe.join(" "),
                detail: String::from_utf8_lossy(&result.stderr).trim().to_owned(),
            });
        }
    }

    staged.persist(&installed).map_err(|error| Refusal::Io {
        context: installed.display().to_string(),
        source: error.error,
    })
}
