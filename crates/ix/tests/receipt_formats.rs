// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Receipts of every stored format, read and changed by the built host (FR-060).
//! Build the module-fixture example alongside the host.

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

use ix_marketplace::CatalogSources;
use ix_marketplace::lifecycle::switch_guard;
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
#[trace("FR-060-AC-10", "FR-057-AC-2")]
fn a_switch_reads_every_recorded_withdrawal() -> Test {
    let site = Site::new()?;
    let directory = site.root.path();
    let published = package::publish(directory, &site.program, MANIFEST, &[])?;
    CatalogSources::new(site.state.join("marketplace")).add(package::source(directory)?)?;
    let refresh = ["marketplace", "refresh", "--source", "fixture"];
    let fetched = site.run(&refresh)?;
    assert!(fetched.status.success(), "{fetched:?}");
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
        switch_guard(&site.state)?.confirm()?;
    }
    // A switch cannot continue after a decision changed.
    let guard = switch_guard(&site.state)?;
    let ledger = fs::read_dir(site.state.join("marketplace"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().contains("withdrawals-"))
        .ok_or("no ledger")?;
    let decisions = fs::read_to_string(&ledger)?;
    fs::write(&ledger, decisions.replace("Fixture", "Changed"))?;
    assert!(guard.confirm().is_err());
    Ok(())
}

/// The text of a stored generation without what version 1 does not have. An empty scope
/// has version 1 already.
fn version_one(text: &str) -> String {
    match text.split_once(",\"history\":") {
        Some((members, _)) => format!(
            "{}}}",
            members.replacen("\"version\":2", "\"version\":1", 1)
        ),
        None => text.to_owned(),
    }
}

/// Rewrites the module state to the records that `rust-v0.1.0` wrote.
fn restore_original_records(site: &Site) -> Test {
    let authority = site.state.join("module-lifecycle/v1/authority.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&authority)?)?;
    let members = record.as_object_mut().ok_or("authority")?;
    // Only a catalog approval raises the version of this record.
    if members.insert("version".into(), json!(1)) == Some(json!(2)) {
        members.remove("registrations").ok_or("registrations")?;
    }
    assert!(!members.contains_key("registrations"));
    fs::write(&authority, record.to_string())?;
    let current = site.active_path()?;
    for entry in fs::read_dir(current.parent().ok_or("generations")?)? {
        let path = entry?.path();
        // The sealed manifest and lock keep their exact bytes.
        let mut text = version_one(&fs::read_to_string(&path)?);
        // The receipt evidence follows every original member.
        if let Some(start) = text.find(",\"party\":") {
            let end = text.find("}],\"active\":").ok_or("active")?;
            assert!(start < end, "{text}");
            text.replace_range(start..end, "");
        }
        let generation: Value = serde_json::from_str(&text)?;
        assert_eq!(generation.get("version"), Some(&json!(1)));
        if let Some(receipt) = generation.pointer("/receipts/0").and_then(Value::as_object) {
            assert_eq!(receipt.len(), 8, "{receipt:?}");
        }
        fs::write(&path, text)?;
    }
    Ok(())
}

#[test]
#[trace("FR-060-AC-5", "FR-214-AC-9")]
fn an_original_link_keeps_its_receipt_activation_and_grant_and_starts() -> Test {
    for scope in [&[][..], &["--project"]] {
        let site = Site::new()?;
        site.link(scope)?;
        site.approve(&[GRANT, scope].concat());
        let read = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
            let output = site.run(args)?;
            assert!(output.status.success(), "{output:?}");
            Ok(serde_json::from_slice(&output.stdout)?)
        };
        let inventory = [&["modules", "--json"][..], scope].concat();
        let authority = ["modules", "authority", "--json"];
        let (listed, decided) = (read(&inventory)?, read(&authority)?);
        assert!(
            listed
                .pointer("/0/activation")
                .is_some_and(|id| !id.is_null())
        );
        assert!(decided.pointer("/trust/0/id").is_some(), "{decided}");
        assert!(decided.pointer("/grants/0/id").is_some(), "{decided}");

        restore_original_records(&site)?;
        let original = capture(&site.state)?;
        assert_eq!(read(&inventory)?, listed);
        assert_eq!(read(&authority)?, decided);
        assert_eq!(site.run(RUN)?.status.code(), Some(7));
        assert_eq!(capture(&site.state)?, original, "reading changed the state");

        // The next change keeps the decisions of the original release.
        let directory = site.root.path().join("linked");
        let manifest = MANIFEST.replace("1.0.0", "1.0.1");
        fs::write(directory.join("ix-module.toml"), manifest)?;
        let link = ["link", directory.to_str().ok_or("link path")?, "--inactive"];
        site.approve(&[&link, scope].concat());
        assert_eq!(site.run(RUN)?.status.code(), Some(7));
        assert_eq!(read(&authority)?.get("grants"), decided.get("grants"));
    }
    Ok(())
}

#[test]
#[trace("FR-060-AC-9", "FR-214-AC-9")]
fn an_original_catalog_receipt_is_kept_and_starts_after_a_new_approval() -> Test {
    let site = Site::new()?;
    let directory = site.root.path();
    package::publish(directory, &site.program, MANIFEST, &[])?;
    CatalogSources::new(site.state.join("marketplace")).add(package::source(directory)?)?;
    site.approve(&["install", DEMO]);
    assert_eq!(site.run(RUN)?.status.code(), Some(7));
    restore_original_records(&site)?;

    let rows = || -> Result<Vec<Value>, Box<dyn Error>> {
        let listing = site.run(&["modules", "--json"])?;
        assert!(listing.status.success(), "{listing:?}");
        Ok(serde_json::from_slice(&listing.stdout)?)
    };
    let before = rows()?;
    let [original] = before.as_slice() else {
        return Err(format!("{before:?}").into());
    };
    assert_eq!(original.get("ineligible"), Some(&json!("trust_denied")));
    site.refuse(RUN, "trust_denied")?;
    assert!(site.run(&["modules", "repair"])?.status.success());

    site.approve(&["install", DEMO]);
    assert_eq!(site.run(RUN)?.status.code(), Some(7));
    let after = rows()?;
    assert_eq!(after.len(), 2, "{after:?}");
    let kept = after
        .iter()
        .find(|row| row.get("receipt") == original.get("receipt"))
        .ok_or("the original receipt is gone")?;
    assert_eq!(kept.get("ineligible"), Some(&json!("trust_denied")));
    Ok(())
}

#[test]
#[trace("FR-060-AC-5", "FR-057-AC-2")]
fn a_retained_enriched_generation_permits_a_grant() -> Test {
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
    let original = version_one(&fs::read_to_string(&previous)?);
    let retained = original.replacen(
        "\"verification\":",
        r#""review":null,"registration":null,"party":"linked","verification":"#,
        1,
    );
    assert_ne!(original, retained);
    fs::write(&previous, &retained)?;
    let launched = site.run(RUN)?;
    assert_eq!(launched.status.code(), Some(7), "{launched:?}");
    site.refuse(GRANT, "approval_required")?;
    site.approve(GRANT);
    let authority = site.run(&["modules", "authority", "--json"])?;
    let authority: Value = serde_json::from_slice(&authority.stdout)?;
    assert!(authority.pointer("/grants/0/id").is_some(), "{authority}");
    assert_eq!(fs::read(&current)?, ordinary);
    assert_eq!(fs::read_to_string(&previous)?, retained);
    Ok(())
}
