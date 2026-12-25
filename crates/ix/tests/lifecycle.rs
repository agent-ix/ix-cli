// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Base host module routes and fail-closed assembly.
#![allow(clippy::unwrap_used)]

use std::process::{Command, Output};

use ix_trace_rs::trace;

fn ix(root: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ix"))
        .env_remove("IX_CONFIG_ROOT")
        .arg("--config-root")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
#[trace("FR-115-AC-1", "FR-117-AC-3", "FR-119-AC-3")]
fn base_distribution_reserves_routes_and_refuses_missing_admission() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("fresh-root");
    let listed = ix(&root, &["modules", "--json"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert_eq!(listed.stdout, b"[]\n");

    let repaired = ix(&root, &["modules", "repair", "--json"]);
    assert!(
        repaired.status.success(),
        "{}",
        String::from_utf8_lossy(&repaired.stderr)
    );

    let refusal = ix(
        &root,
        &["--diagnostics-format", "json", "install", "fixture/tool"],
    );
    assert!(!refusal.status.success());
    let diagnostic = String::from_utf8(refusal.stderr).unwrap();
    assert!(diagnostic.contains("admission_unavailable"), "{diagnostic}");

    let scope = ix(&root, &["--no-project-config", "modules", "--project"]);
    assert!(!scope.status.success());
    assert!(!root.exists());

    let help = ix(&root, &["--help"]);
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    for command in ["modules", "install", "link", "rollback", "uninstall"] {
        assert!(help.contains(command), "{help}");
    }
}
