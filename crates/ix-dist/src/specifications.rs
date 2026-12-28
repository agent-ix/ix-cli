// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The specification modules of the standard download, installed by the Quoin of its starter set.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use ix_trace_rs::implements;

use crate::{Code, Error, Result, members, publish, read};

/// Program of the `agent-ix/quoin` package.
const PROGRAM: &str = "bin/quoin";
/// Where Quoin installs specification modules below its `IX_HOME`.
const INSTALLED: &str = "filament/modules";
/// File that makes a directory a specification module.
const MANIFEST: &str = "manifest.yaml";

/// Runs the program of the checked `quoin` package in a temporary home and copies the default
/// specification modules that it installs there into the new directory `output`.
///
/// # Errors
/// Refuses a package without the program, a failed installation, and a result without a module or
/// with another kind of entry than files and directories.
#[implements("FR-214-AC-17")]
pub(crate) fn install(package: &[u8], output: &Path) -> Result<()> {
    let home = tempfile::tempdir().map_err(Error::storage(output))?;
    let program = home.path().join("quoin");
    let bytes = members(package, &[PROGRAM].into())
        .map_err(Error::storage(Path::new(PROGRAM)))?
        .remove(PROGRAM)
        .ok_or_else(|| Error::new(Code::Inputs, format!("the quoin package has no {PROGRAM}")))?;
    fs::write(&program, bytes).map_err(Error::storage(&program))?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))
        .map_err(Error::storage(&program))?;

    let root = home.path().join(".ix");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut command = Command::new(&program);
    command
        .args(["module", "ensure-defaults"])
        .env_clear()
        .env("PATH", path)
        .env("HOME", home.path())
        .env("IX_HOME", &root)
        .current_dir(home.path());
    let result = crate::output(&mut command).map_err(Error::storage(&program))?;
    if !result.status.success() {
        let reason = String::from_utf8_lossy(&result.stderr);
        let message = format!("quoin module ensure-defaults failed: {}", reason.trim());
        return Err(Error::new(Code::Inputs, message));
    }

    let installed = root.join(INSTALLED);
    let module = |entry: fs::DirEntry| entry.path().join(MANIFEST).is_file();
    let found = installed
        .read_dir()
        .is_ok_and(|mut entries| entries.any(|entry| entry.is_ok_and(module)));
    if !found {
        let message = "quoin module ensure-defaults installed no specification module";
        return Err(Error::new(Code::Inputs, message));
    }
    copy(&installed, output)
}

/// Copies a directory of regular files and directories to a new one.
fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to).map_err(Error::storage(to))?;
    for entry in from.read_dir().map_err(Error::storage(from))? {
        let entry = entry.map_err(Error::storage(from))?;
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(Error::storage(&path))?;
        if kind.is_dir() {
            copy(&path, &target)?;
        } else if kind.is_file() {
            publish(&target, &read(&path)?)?;
        } else {
            let message = format!("{} is not a regular file", path.display());
            return Err(Error::new(Code::Inputs, message));
        }
    }
    Ok(())
}
