// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The assembled host on a disposable macOS age store. Every command pins the age
//! backend, so none of them opens a keychain.

#![cfg(target_os = "macos")]

use std::error::Error;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use ix_trace_rs::trace;

const IDENTITY: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");

fn ix(root: &Path, selector: Option<&str>, args: &[&str]) -> io::Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
    command
        .env_clear()
        .env("HOME", root)
        .env("IX_SECRETS_BACKEND", "age-file")
        .current_dir(root)
        .arg("--config-root")
        .arg(root)
        .args(args);
    if let Some(selector) = selector {
        command.env("IX_AGE_STORE", selector);
    }
    command.output()
}

fn succeeds(output: &Output) -> String {
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{diagnostics}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
#[trace("FR-080-AC-16")]
fn the_host_reads_the_npm_store_and_changes_only_the_isolated_one() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let blobs = root.join("secrets.d");
    fs::create_dir(&blobs)?;
    for directory in [&root, &blobs] {
        fs::set_permissions(directory, Permissions::from_mode(0o700))?;
    }
    let source = [
        (root.join("secrets.key"), IDENTITY),
        (blobs.join("core.age"), BLOB),
    ];
    for (path, bytes) in &source {
        fs::write(path, bytes)?;
        fs::set_permissions(path, Permissions::from_mode(0o600))?;
    }
    let which = ["secrets", "which", "core.github-token"];
    let remove = ["secrets", "rm", "core.github-token"];

    assert_eq!(succeeds(&ix(&root, None, &which)?), "age-file");
    let refused = ix(&root, None, &remove)?;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("secret_shared_age_read_only"));

    let isolated = Some("isolated");
    succeeds(&ix(&root, isolated, &["secrets", "age", "import"])?);
    assert_eq!(succeeds(&ix(&root, isolated, &which)?), "age-file");
    succeeds(&ix(&root, isolated, &remove)?);
    assert_eq!(succeeds(&ix(&root, isolated, &which)?), "unset");
    for (path, bytes) in &source {
        assert_eq!(fs::read(path)?, *bytes);
    }
    Ok(())
}
