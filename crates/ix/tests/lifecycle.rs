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
#[trace("FR-115-AC-1", "FR-117-AC-3")]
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

#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../ix-marketplace/tests/lifecycle/fixture.rs"]
mod marketplace_fixture;

/// Every persisted lifecycle file with its bytes.
#[cfg(unix)]
fn state(root: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                files.insert(path, bytes);
            }
        }
    }
    files
}

/// Requires a refused listing that leaves every persisted byte unchanged.
#[cfg(unix)]
fn refused_listing(root: &std::path::Path) -> serde_json::Value {
    let before = state(root);
    let listing = ix(root, &["--diagnostics-format", "json", "modules"]);
    assert!(!listing.status.success());
    assert!(listing.stdout.is_empty());
    assert_eq!(state(root), before);
    serde_json::from_slice(&listing.stderr).unwrap()
}

#[cfg(unix)]
#[test]
#[trace("FR-063-AC-8", "FR-119-AC-1", "FR-119-AC-3")]
fn deployed_host_reopens_structured_receipts_and_repairs_pending_state() {
    use ix_marketplace::lifecycle::{FailurePoint, LifecycleCode, Uninterrupted};
    use marketplace_fixture::{Fault, Fixture, Manifest, add};
    use serde_json::{Value, json};
    use std::fs;

    for use_predecessor in [true, false] {
        let fixture = Fixture::new();
        for command in [&["modules", "--json"][..], &["modules", "repair", "--json"]] {
            assert!(ix(&fixture.root, command).status.success());
            assert!(state(&fixture.root).is_empty());
        }
        let first = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
        let second = fixture.publish("tool", "2.0.0", Manifest::command("tool"));
        let installer = fixture.installer();
        let previous = add(&installer, fixture.lock(&[&first]), true, &Uninterrupted).unwrap();
        assert_eq!(
            add(
                &installer,
                fixture.lock(&[&second]),
                true,
                &Fault(FailurePoint::ReferenceSync)
            )
            .unwrap_err()
            .code(),
            LifecycleCode::PublicationUncertain
        );

        let scope = fixture.scope_directory();
        let marker = scope.join("intent.json");
        let reference = scope.join("current.json");
        if use_predecessor {
            fs::write(
                &reference,
                json!({"version":1,"id":previous.generation}).to_string(),
            )
            .unwrap();
        }
        let error = refused_listing(&fixture.root);
        assert_eq!(error.get("kind").unwrap(), "publication_uncertain");
        let remedy = error.get("remedy").unwrap().as_str().unwrap();
        assert!(remedy.contains("ix modules repair"), "{remedy}");

        let mut expected = state(&fixture.root);
        let repaired = ix(&fixture.root, &["modules", "repair", "--json"]);
        assert!(
            repaired.status.success(),
            "{}",
            String::from_utf8_lossy(&repaired.stderr)
        );
        expected.remove(&marker).unwrap();
        assert_eq!(state(&fixture.root), expected);

        let listed = ix(&fixture.root, &["modules", "--json"]);
        assert!(
            listed.status.success(),
            "{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let rows: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
        let versions: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.pointer("/artifact/version").unwrap().as_str().unwrap(),
                    !row.get("activation").unwrap().is_null(),
                )
            })
            .collect();
        if use_predecessor {
            assert_eq!(versions, [("1.0.0", true)]);
        } else {
            assert_eq!(versions, [("1.0.0", true), ("2.0.0", false)]);
        }
        let human = ix(&fixture.root, &["modules"]);
        assert!(human.status.success());
        let human = String::from_utf8(human.stdout).unwrap();
        for row in installer.list().unwrap() {
            assert!(human.contains(&row.receipt.to_string()), "{human}");
        }

        fs::write(&reference, r#"{"version":1,"id":1,"unknown":true}"#).unwrap();
        let error = refused_listing(&fixture.root);
        assert_eq!(error.get("kind").unwrap(), "state_invalid");
    }
}
