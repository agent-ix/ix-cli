// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! File-backed telemetry on a protected macOS volume.

#![cfg(target_os = "macos")]

use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::Command;

use exacl::{AclEntry, Perm, setfacl};
use ix_trace_rs::trace;
use serde_json::Value;

#[test]
#[trace("FR-087-AC-8", "FR-204-AC-8")]
fn confirmed_apfs_consent_publishes_only_through_allowed_paths() -> io::Result<()> {
    let temporary = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let home = temporary.path().canonicalize()?;
    let volume = rustix::fs::fstatfs(File::open(&home)?)?;
    assert!(
        volume
            .f_fstypename
            .iter()
            .map(|character| character.to_ne_bytes()[0])
            .take_while(|byte| *byte != 0)
            .eq(*b"apfs"),
        "the macOS delivery fixture requires an APFS volume"
    );
    let xdg = home.join("xdg");
    let root = xdg.join("ix");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)?;
    let settings = root.join("config.yaml");
    let record = root.join("telemetry/operation.json");
    let run = |args: &[&str]| -> io::Result<()> {
        let output = Command::new(env!("CARGO_BIN_EXE_ix"))
            .env_clear()
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg)
            .env("IX_OFFICIAL_CATALOG", "off")
            .current_dir(&home)
            .args(args)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(())
    };
    let get = ["config", "get", "theme"];
    let assert_record = || -> io::Result<()> {
        let event: Value = serde_json::from_slice(&fs::read(&record)?)?;
        assert_eq!(event.get("operation"), Some(&Value::from("config")));
        assert_eq!(event.get("outcome"), Some(&Value::from("ok")));
        assert_eq!(fs::metadata(&record)?.permissions().mode() & 0o777, 0o600);
        fs::remove_file(&record)
    };

    run(&["config", "set", "telemetry.enabled", "true"])?;
    run(&get)?;
    assert_record()?;

    setfacl(
        &[&settings],
        &[AclEntry::deny_group("everyone", Perm::DELETE, None)],
        None,
    )?;
    run(&get)?;
    assert_record()?;
    setfacl(
        &[&settings],
        &[AclEntry::allow_group("everyone", Perm::READ, None)],
        None,
    )?;
    run(&get)?;
    assert!(
        !record.exists(),
        "an allowing ACL on the file disables delivery"
    );
    setfacl(&[&settings], &[], None)?;

    setfacl(
        &[&xdg],
        &[AclEntry::allow_group("everyone", Perm::READ, None)],
        None,
    )?;
    run(&get)?;
    assert!(
        !record.exists(),
        "an allowing ACL on an ancestor disables delivery"
    );
    setfacl(&[&xdg], &[], None)?;
    Ok(())
}
