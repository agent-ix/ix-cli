// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Tunnel routes of the built host that need no provider.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output};

use ix_trace_rs::trace;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Run the host with no provider executable on its path.
fn ix(root: &Path, args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_ix"))
        .env_clear()
        .env("HOME", root)
        .env("PATH", root.join("no-provider-in-this-path"))
        .env("IX_CONFIG_ROOT", root.join("ix"))
        .current_dir(root)
        .arg("--no-project-config")
        .args(args)
        .output()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
#[trace("FR-121-AC-1", "FR-121-AC-2")]
fn the_base_domain_is_read_and_changed_without_a_provider() -> TestResult {
    let root = tempfile::tempdir()?;
    let read = ix(root.path(), &["tunnel", "domain"])?;
    assert!(read.status.success(), "{}", text(&read.stderr));
    assert!(text(&read.stdout).contains("agent-ix.dev"));
    assert!(!root.path().join("ix").exists());

    let settings = root.path().join("ix/config.d/local.yaml");
    let seed = ix(
        root.path(),
        &["config", "set", "local", "tunnel.autoStart", "true"],
    )?;
    assert!(seed.status.success(), "{}", text(&seed.stderr));
    let set = ix(root.path(), &["tunnel", "domain", "example.dev"])?;
    assert!(set.status.success(), "{}", text(&set.stderr));
    let stored = std::fs::read_to_string(&settings)?;
    assert!(stored.contains("autoStart: true") && stored.contains("baseDomain: example.dev"));
    let read = ix(root.path(), &["tunnel", "domain"])?;
    assert!(text(&read.stdout).contains("example.dev"));

    for bad in [
        "localhost",
        "*.example.dev",
        "https://example.dev",
        "Example.dev",
        "",
    ] {
        let refused = ix(root.path(), &["tunnel", "domain", bad])?;
        assert_eq!(refused.status.code(), Some(2), "{bad}");
        assert_eq!(std::fs::read_to_string(&settings)?, stored, "{bad}");
    }
    // Another writer holds the settings, and then the directory refuses the write.
    let lock = root.path().join("ix/config.d/local.yaml.lock");
    std::fs::write(&lock, format!("{}\n", std::process::id()))?;
    let busy = ix(root.path(), &["tunnel", "domain", "other.dev"])?;
    assert!(!busy.status.success());
    std::fs::remove_file(&lock)?;
    assert_eq!(std::fs::read_to_string(&settings)?, stored);
    let directory = root.path().join("ix/config.d");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))?;
    let refused = ix(root.path(), &["tunnel", "domain", "other.dev"]);
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    let refused = refused?;
    assert!(!refused.status.success());
    assert_eq!(text(&refused.stdout), "");
    assert_eq!(std::fs::read_to_string(&settings)?, stored);
    Ok(())
}

#[test]
#[trace("FR-123-AC-4")]
fn the_distribution_refuses_a_live_start_before_anything_else() -> TestResult {
    let root = tempfile::tempdir()?;
    let refused = ix(root.path(), &["tunnel", "up"])?;
    assert_eq!(refused.status.code(), Some(1));
    let message = text(&refused.stderr);
    assert!(message.contains("tunnel/routing-profile.yaml"), "{message}");
    assert_eq!(text(&refused.stdout), "");
    assert_eq!(std::fs::read_dir(root.path())?.count(), 0);
    Ok(())
}
