// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Restore the supported previous binary over an installed candidate (FR-192).

use std::fs::{self, Permissions};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use ix_trace_rs::implements;

use crate::candidate::{Record, Refusal, digest, file_digest, output};

/// A persisted format under the configuration root and the command that reads it.
pub(crate) struct Format {
    /// How the candidate record names the format.
    pub(crate) name: &'static str,
    probe: &'static [&'static str],
    /// A probe that needs more than local files runs only when this file exists.
    only_with: Option<&'static str>,
}

const fn format(name: &'static str, probe: &'static [&'static str]) -> Format {
    Format {
        name,
        probe,
        only_with: None,
    }
}

/// State that a candidate writes and the previous binary has to read.
pub(crate) const FORMATS: [Format; 6] = [
    format(
        "config: unversioned YAML namespaces that refuse unknown fields",
        &["config", "doctor"],
    ),
    format(
        "module-lifecycle/v1: receipts and active generations",
        &["modules", "--json"],
    ),
    format(
        "module-lifecycle/v1: operator authority",
        &["modules", "authority", "--json"],
    ),
    format(
        "marketplace/sources.json: versioned source registry",
        &["marketplace", "list"],
    ),
    format(
        "elements-taps.yaml: element tap list",
        &["elements", "tap", "list"],
    ),
    Format {
        name: "tunnel/state.json: versioned tunnel records",
        probe: &["tunnel", "status"],
        // The status also observes the cluster, so it cannot pass without one.
        only_with: Some("tunnel/state.json"),
    },
];

pub(crate) struct Request<'a> {
    pub(crate) install: &'a Path,
    pub(crate) previous: &'a Path,
    pub(crate) config_root: &'a Path,
}

/// Replace the candidate only after the previous binary has read the current state.
///
/// `environment` prepares each probe; the operator command passes its own environment.
#[implements("FR-192-AC-1", "FR-192-AC-2", "FR-192-AC-3", "FR-057-AC-2")]
pub(crate) fn restore(
    record: &Record,
    request: &Request<'_>,
    environment: &dyn Fn(&mut Command),
) -> Result<(), Refusal> {
    // An absent root holds no state, so reading it would prove nothing.
    let root = request.config_root;
    if !root.try_exists().map_err(Refusal::io(root))? || !root.is_dir() {
        let root = root.display().to_string();
        return Err(Refusal::NoConfigRoot(root));
    }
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

    if digest(&bytes) != record.previous.binary_sha256 {
        return Err(Refusal::WrongPrevious(
            request.previous.display().to_string(),
        ));
    }

    for format in &FORMATS {
        if let Some(file) = format.only_with {
            let file = request.config_root.join(file);
            if !file.try_exists().map_err(Refusal::io(&file))? {
                continue;
            }
        }
        let probe = format.probe;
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
