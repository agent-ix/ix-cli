// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Candidate-only persistence cases for the pinned original reader.
//! Build the module-fixture example alongside the host. These synthetic cases do
//! not qualify a native switch or identify an executable as a historical writer.

#![cfg(unix)]
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "the shared terminal harness asserts on PTY errors"
)]

#[path = "support/approval.rs"]
mod approval;
#[path = "support/package.rs"]
mod package;

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ix_cli_kit::Outcome;
use ix_marketplace::CatalogSources;
#[cfg(feature = "catalog-writer")]
use ix_marketplace::lifecycle::{LifecycleCode, rollback_guard};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

const IX: &str = env!("CARGO_BIN_EXE_ix");
const DEMO: &str = "agent-ix/demo-tools";
const RUN: &[&str] = &["demo", "export", "exit", "7"];
const MANIFEST: &str = r#"
manifest_version = 1
id = "agent-ix/demo-tools"
version = "1.0.0"
[compatibility]
host = "*"
protocols = [1]
[[commands]]
root = "demo"
[[commands.routes]]
path = ["inspect"]
help = "Inspect"
executable = { entrypoint = "bin/demo", mode = "structured" }
[[commands.routes.arguments]]
name = "scenario"
kind = "positional"
help = "Scenario"
[[commands.routes]]
path = ["export"]
help = "Export"
executable = { entrypoint = "bin/demo", mode = "passthrough" }
[[secrets]]
name = "service-token"
description = "Service credential"
"#;

const GRANT: &[&str] = &[
    "modules",
    "grant",
    DEMO,
    "demo",
    "inspect",
    "--operation",
    "fixture.lookup@1",
    "--audience",
    "https://catalog.example",
    "--secret",
    "service-token",
];

type Test = Result<(), Box<dyn Error>>;
type Files = BTreeMap<PathBuf, Vec<u8>>;

/// Capture every durable file including pending publication and cached metadata.
/// Lock files are rendezvous points and contain no publication state.
fn capture(directory: &Path) -> Result<Files, std::io::Error> {
    let mut files = Files::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(capture(&path)?);
        } else if path.extension().is_none_or(|ext| ext != "lock") {
            files.insert(path.clone(), fs::read(path)?);
        }
    }
    Ok(files)
}

struct Site {
    root: TempDir,
    state: PathBuf,
    program: PathBuf,
}

impl Site {
    fn new() -> Result<Self, Box<dyn Error>> {
        let host = Path::new(IX);
        let root = tempfile::tempdir_in(host.parent().ok_or("host lacks directory")?)?;
        let state = root.path().join("state");
        fs::create_dir(&state)?;
        fs::create_dir(root.path().join("work"))?;
        let program = host.with_file_name("examples/module-fixture");
        Ok(Self {
            root,
            state,
            program,
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(IX);
        cmd.env_clear()
            .env("IX_OFFICIAL_CATALOG", "off")
            .env("HOME", self.root.path())
            .env("PATH", "/usr/bin:/bin")
            .current_dir(self.root.path().join("work"))
            .arg("--config-root")
            .arg(&self.state)
            .args(args);
        cmd
    }

    fn run(&self, args: &[&str]) -> Result<Output, std::io::Error> {
        self.command(args).stdin(Stdio::null()).output()
    }

    fn approve(&self, args: &[&str]) {
        let output = approval::answer(self.command(args), "y");
        assert!(output.status.success(), "{output:?}");
    }

    fn refuse(&self, args: &[&str], kind: &str) -> Test {
        let persisted = || {
            self.state
                .try_exists()?
                .then(|| capture(&self.state))
                .transpose()
        };
        let before = persisted()?;
        let output = self.run(&[&["--diagnostics-format=json"], args].concat())?;
        assert!(!output.status.success(), "{output:?}");
        let records = String::from_utf8(output.stderr)?;
        let diagnostics = records
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            diagnostics.last().and_then(|row| row.get("kind")),
            Some(&json!(kind)),
            "{records}"
        );
        if kind == "rollback_incompatible" {
            assert_eq!(
                output.status.code(),
                Some(i32::from(Outcome::Refused.code())),
                "{records}"
            );
            assert_eq!(diagnostics.len(), 1, "approval before refusal: {records}");
            assert!(records.contains("rust-v0.1.0"), "{records}");
        }
        assert_eq!(before, persisted()?, "a refusal changed state");
        Ok(())
    }

    fn link(&self, scope: &[&str]) -> Test {
        let directory = self.root.path().join("linked");
        fs::create_dir_all(directory.join("bin"))?;
        fs::hard_link(&self.program, directory.join("bin/demo"))?;
        fs::write(directory.join("ix-module.toml"), MANIFEST)?;
        self.approve(&[&["link", directory.to_str().ok_or("link path")?], scope].concat());
        Ok(())
    }

    fn active_path(&self) -> Result<PathBuf, Box<dyn Error>> {
        let mut scopes = fs::read_dir(self.state.join("module-lifecycle/v1/scopes"))?;
        let scope = scopes.next().ok_or("no enrolled scope")??.path();
        assert!(scopes.next().is_none());
        let pointer: Value = serde_json::from_slice(&fs::read(scope.join("current.json"))?)?;
        let id = pointer
            .get("id")
            .and_then(Value::as_u64)
            .ok_or("generation ID")?;
        Ok(scope.join("generations").join(format!("{id}.json")))
    }
}

#[test]
#[trace("FR-060-AC-5", "FR-060-AC-6", "FR-057-AC-2")]
fn ordinary_links_reopen_without_migrating_or_reviving_authority() -> Test {
    for scope in [&[][..], &["--project"]] {
        let site = Site::new()?;
        site.link(scope)?;
        let file = site.active_path()?;
        let original = fs::read_to_string(&file)?;
        let generation: Value = serde_json::from_str(&original)?;
        let receipt = generation
            .pointer("/receipts/0")
            .and_then(Value::as_object)
            .ok_or("receipt")?;
        let base = [
            "id",
            "artifact",
            "origin",
            "verification",
            "seal",
            "manifest",
            "lock",
            "dependencies",
        ];
        assert_eq!(receipt.len(), base.len(), "{receipt:?}");
        assert!(base.iter().all(|name| receipt.contains_key(*name)));
        let inventory = [&["modules", "--json"][..], scope].concat();
        let listing = site.run(&inventory)?;
        assert!(listing.status.success(), "{listing:?}");
        site.approve(&[GRANT, scope].concat());
        let authority = site.run(&["modules", "authority", "--json"])?;
        assert!(authority.status.success(), "{authority:?}");

        // Extend the envelope only. Re-encoding the sealed manifest or lock
        // through a generic JSON value would change what the reader verifies.
        for extension in [
            "",
            r#""review":null,"registration":null,"#,
            r#""review":null,"registration":null,"party":"linked","#,
            r#""review":null,"registration":null,"party":"linked","assignments":[],"#,
        ] {
            let shape = original.replacen(
                "\"verification\":",
                &format!("{extension}\"verification\":"),
                1,
            );
            assert!(extension.is_empty() || shape != original);
            fs::write(&file, shape)?;
            let before = capture(&site.state)?;
            let reopened = site.run(&inventory)?;
            assert!(reopened.status.success(), "{reopened:?}");
            assert_eq!(reopened.stdout, listing.stdout);
            assert_eq!(
                site.run(&["modules", "authority", "--json"])?.stdout,
                authority.stdout
            );
            let result = site.run(RUN)?;
            assert_eq!(result.status.code(), Some(7), "{result:?}");
            assert_eq!(before, capture(&site.state)?);
        }

        fs::write(&file, &original)?;
        let granted: Value = serde_json::from_slice(&authority.stdout)?;
        let serial = granted
            .pointer("/grants/0/id")
            .ok_or("grant ID")?
            .to_string();
        site.approve(&["modules", "revoke", "--grant", &serial]);
        let after = site.run(&["modules", "authority", "--json"])?;
        let revoked: Value = serde_json::from_slice(&after.stdout)?;
        assert_eq!(revoked.get("grants"), Some(&json!([])));
        assert_eq!(revoked.get("trust"), granted.get("trust"));
        site.approve(&["modules", "revoke", "--publisher", "agent-ix"]);
        site.refuse(RUN, "trust_denied")?;
        assert_eq!(fs::read_to_string(file)?, original);
    }
    Ok(())
}

#[test]
#[trace("FR-060-AC-4", "FR-060-AC-8")]
fn malformed_evidence_cannot_reach_the_program_or_be_repaired_by_inventory() -> Test {
    let site = Site::new()?;
    site.link(&[])?;
    let file = site.active_path()?;
    let original = fs::read_to_string(&file)?;
    for extension in [
        r#""review":null,"#,
        r#""party":"linked","review":null,"registration":[1],"#,
        r#""party":"community","review":null,"registration":null,"#,
        r#""review":null,"registration":null,"registration":null,"#,
    ] {
        let damaged = original.replacen(
            "\"verification\":",
            &format!("{extension}\"verification\":"),
            1,
        );
        fs::write(&file, damaged)?;
        let marker = site.root.path().join("entered");
        site.refuse(
            &["demo", "export", "record", marker.to_str().ok_or("marker")?],
            "state_invalid",
        )?;
        assert!(!marker.try_exists()?);
        site.refuse(&["modules", "--json"], "state_invalid")?;
    }
    Ok(())
}

#[test]
#[trace("FR-060-AC-7", "FR-060-AC-10", "FR-057-AC-2")]
fn a_durable_withdrawal_is_refused_or_ends_the_rollback_window() -> Test {
    let site = Site::new()?;
    let directory = site.root.path();
    let published = package::publish(directory, &site.program, MANIFEST, &[])?;
    CatalogSources::new(site.state.join("marketplace")).add(package::source(directory)?)?;
    let refresh = ["marketplace", "refresh", "--source", "fixture"];
    let fetched = site.run(&refresh)?;
    assert!(fetched.status.success(), "{fetched:?}");
    #[cfg(not(feature = "catalog-writer"))]
    for args in [&["install", DEMO][..], &["install", DEMO, "--project"]] {
        site.refuse(args, "rollback_incompatible")?;
    }
    let path = directory.join("ix-index.json");
    let mut index: Value = serde_json::from_slice(&fs::read(&path)?)?;
    index.as_object_mut().ok_or("catalog")?.insert(
        "withdrawals".into(),
        json!([{
            "module": DEMO,"version":"1.0.0","digests":[published.digest],
            "status":"blocked","revision":1,"reason":"Fixture"
        }]),
    );
    fs::write(&path, index.to_string())?;
    #[cfg(not(feature = "catalog-writer"))]
    site.refuse(&refresh, "rollback_incompatible")?;
    #[cfg(feature = "catalog-writer")]
    for (status, revision) in [("blocked", 1), ("lifted", 2)] {
        let withdrawal = index
            .pointer_mut("/withdrawals/0")
            .and_then(Value::as_object_mut)
            .ok_or("withdrawal")?;
        withdrawal.insert("status".into(), json!(status));
        withdrawal.insert("revision".into(), json!(revision));
        fs::write(&path, index.to_string())?;
        let recorded = site.run(&refresh)?;
        assert!(recorded.status.success(), "{recorded:?}");
        // The pinned reader ignores the ledger, even when it only lifts a block.
        assert_eq!(
            rollback_guard(&site.state).err().map(|error| error.code()),
            Some(LifecycleCode::RollbackIncompatible),
            "{status}"
        );
    }
    Ok(())
}

#[test]
#[cfg(not(feature = "catalog-writer"))]
#[trace("FR-060-AC-7", "FR-057-AC-2")]
fn missing_root_is_not_created_when_catalog_selection_is_incompatible() -> Test {
    let mut site = Site::new()?;
    let parent = site.root.path().join("missing");
    site.state = parent.join("user");
    let linked = site.root.path().join("candidate");
    fs::create_dir_all(linked.join("bin"))?;
    fs::hard_link(&site.program, linked.join("bin/demo"))?;
    fs::write(linked.join("ix-module.toml"), MANIFEST)?;
    let lock = site.root.path().join("catalog.lock");
    // The presence of a dependency lock selects catalog resolution before
    // opening the file. No registration, download or approval is needed.
    for args in [
        &["install", DEMO][..],
        &["install", DEMO, "--project"],
        &[
            "link",
            linked.to_str().ok_or("link path")?,
            "--dependency-lock",
            lock.to_str().ok_or("lock path")?,
        ],
    ] {
        site.refuse(args, "rollback_incompatible")?;
        assert!(!parent.try_exists()?, "created the parent for {args:?}");
        assert!(!lock.try_exists()?);
    }
    Ok(())
}

#[test]
#[trace("FR-060-AC-7", "FR-057-AC-2")]
fn a_retained_enriched_generation_prevents_a_grant_before_the_operator_prompt() -> Test {
    let site = Site::new()?;
    site.link(&[])?;
    let previous = site.active_path()?;
    let linked = site.root.path().join("linked");
    fs::write(
        linked.join("ix-module.toml"),
        MANIFEST.replace("1.0.0", "1.0.1"),
    )?;
    site.approve(&["link", linked.to_str().ok_or("link path")?]);
    let current = site.active_path()?;
    assert_ne!(previous, current);
    let ordinary = fs::read(&current)?;
    let original = fs::read_to_string(&previous)?;
    let retained = original.replacen(
        "\"verification\":",
        r#""review":null,"registration":null,"party":"linked","verification":"#,
        1,
    );
    assert_ne!(original, retained);
    fs::write(&previous, retained)?;
    let launched = site.run(RUN)?;
    assert_eq!(launched.status.code(), Some(7), "{launched:?}");
    site.refuse(GRANT, "rollback_incompatible")?;
    assert_eq!(fs::read(&current)?, ordinary);
    // Only the old envelope blocked the exact operation. With the original
    // envelope restored the same request gets the operator's grant plan.
    fs::write(previous, original)?;
    site.refuse(GRANT, "approval_required")
}
