// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The assembled host's age refusal on Windows, which has no access adapter.

#![cfg(windows)]

use std::fs;
use std::process::Command;

use ix_trace_rs::trace;
use serde_json::Value;

#[test]
#[ignore = "requires a Windows host; run by hand"]
#[trace("FR-080-AC-9")]
fn the_host_refuses_isolated_age_before_creating_state() -> Result<(), Box<dyn std::error::Error>> {
    let config = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let output = Command::new(env!("CARGO_BIN_EXE_ix"))
        .arg("--config-root")
        .arg(config.path())
        .args(["--no-project-config", "--diagnostics-format=json"])
        .args(["secrets", "which", "core.auth-refresh-token"])
        .env("IX_SECRETS_BACKEND", "age-file")
        .env("IX_AGE_STORE", "isolated")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()?;

    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let diagnostic: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(
        diagnostic.get("kind").and_then(Value::as_str),
        Some("secret_age_unavailable")
    );
    assert!(fs::read_dir(config.path())?.next().is_none());
    Ok(())
}
