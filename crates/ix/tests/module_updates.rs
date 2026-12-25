// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Updates of installed modules through the built host (FR-188).
#![cfg(unix)]
#![allow(clippy::panic, clippy::unwrap_used)]

#[path = "support/approval.rs"]
mod approval;
#[path = "support/package.rs"]
mod package;

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use ix_marketplace::CatalogSources;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

use approval::answer;

type Test = Result<(), Box<dyn Error>>;

const IX: &str = env!("CARGO_BIN_EXE_ix");

/// A state root and a local catalog.
struct Site(TempDir);

impl Site {
    fn new() -> Result<Self, Box<dyn Error>> {
        let host = Path::new(IX).parent().ok_or("the host has no directory")?;
        let site = Self(tempfile::tempdir_in(host)?);
        fs::create_dir(site.0.path().join("state"))?;
        CatalogSources::new(site.0.path().join("state/marketplace"))
            .add(package::source(site.0.path())?)?;
        Ok(site)
    }

    /// List one version of `agent-ix/<name>` that admits the hosts in `host`.
    fn publish(&self, name: &str, version: &str, host: &str, needs: &[&str]) -> Test {
        let manifest = format!(
            r#"
            manifest_version = 1
            id = "agent-ix/{name}"
            version = "{version}"
            [compatibility]
            host = "{host}"
            [[commands]]
            root = "{name}"
            routes = [
              {{ path = [], help = "Run", executable = {{ entrypoint = "bin/run", mode = "passthrough" }} }},
            ]
            "#
        );
        let program: (&str, &[u8], u32) = ("bin/run", b"#!/bin/sh\n", 0o500);
        package::publish_files(self.0.path(), &manifest, &[program], needs)?;
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(IX);
        command
            .env_remove("IX_CONFIG_ROOT")
            .env("IX_OFFICIAL_CATALOG", "off")
            .arg("--config-root")
            .arg(self.0.path().join("state"))
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        Ok(self.command(args).stdin(Stdio::null()).output()?)
    }

    fn approve(&self, args: &[&str]) -> Output {
        let output = answer(self.command(args), "y");
        assert!(output.status.success(), "{output:?}");
        output
    }

    /// The version of each active module.
    fn active(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        let output = self.run(&["modules", "--json"])?;
        assert!(output.status.success(), "{output:?}");
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout)?;
        Ok(rows
            .iter()
            .filter(|row| row.get("activation").is_some_and(|id| !id.is_null()))
            .filter_map(|row| {
                let text = |pointer| row.pointer(pointer).and_then(Value::as_str);
                let name = text("/artifact/module")?.strip_prefix("agent-ix/")?;
                Some((name.to_owned(), text("/artifact/version")?.to_owned()))
            })
            .collect())
    }
}

fn versions(rows: &[(&str, &str)]) -> BTreeMap<String, String> {
    rows.iter()
        .map(|(name, version)| ((*name).to_owned(), (*version).to_owned()))
        .collect()
}

#[trace("FR-188-AC-5")]
#[test]
fn a_module_that_needs_a_newer_host_does_not_hold_back_the_others() -> Test {
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;
    site.publish("beta", "1.0.0", "*", &[])?;
    site.approve(&["install", "agent-ix/alpha"]);
    site.approve(&["install", "agent-ix/beta"]);
    site.publish("alpha", "1.1.0", "*", &[])?;
    site.publish("beta", "1.1.0", ">=99.0.0", &[])?;

    // The named module is refused, although its installation was approved.
    let named = answer(site.command(&["update", "agent-ix/beta"]), "y");
    assert!(!named.status.success(), "{named:?}");
    assert!(String::from_utf8_lossy(&named.stderr).contains("ix update"));
    let before = versions(&[("alpha", "1.0.0"), ("beta", "1.0.0")]);
    assert_eq!(site.active()?, before);

    // One answer is enough, because the second plan has no new artifact.
    let updated = site.approve(&["update", "--modules"]);
    let report = String::from_utf8_lossy(&updated.stderr);
    for part in ["agent-ix/beta 1.1.0 needs a newer ix", "ix update"] {
        assert!(report.contains(part), "{report}");
    }
    assert_eq!(
        site.active()?,
        versions(&[("alpha", "1.1.0"), ("beta", "1.0.0")])
    );

    // Only the held module is left, so nothing changes.
    let held = site.approve(&["update", "--modules"]);
    assert!(String::from_utf8_lossy(&held.stdout).contains("No module was updated."));
    assert_eq!(
        site.active()?,
        versions(&[("alpha", "1.1.0"), ("beta", "1.0.0")])
    );
    Ok(())
}

#[trace("FR-188-AC-5")]
#[test]
fn a_new_dependency_that_needs_a_newer_host_holds_the_module_that_needs_it() -> Test {
    let site = Site::new()?;
    for name in ["alpha", "beta"] {
        site.publish(name, "1.0.0", "*", &[])?;
        site.approve(&["install", &format!("agent-ix/{name}")]);
    }
    site.publish("alpha", "1.1.0", "*", &[])?;
    site.publish("beta", "1.1.0", "*", &["agent-ix/extra"])?;
    site.publish("extra", "1.0.0", ">=99.0.0", &[])?;
    let updated = site.approve(&["update", "--modules"]);
    let report = String::from_utf8_lossy(&updated.stderr);
    assert!(
        report.contains("agent-ix/beta 1.1.0 needs a newer ix"),
        "{report}"
    );
    assert_eq!(
        site.active()?,
        versions(&[("alpha", "1.1.0"), ("beta", "1.0.0")])
    );
    Ok(())
}

#[trace("FR-188-AC-1", "FR-188-AC-3", "FR-188-AC-4")]
#[test]
fn outdated_modules_are_listed_and_change_only_with_approval() -> Test {
    let site = Site::new()?;
    for name in ["alpha", "beta"] {
        site.publish(name, "1.0.0", "*", &[])?;
        site.approve(&["install", &format!("agent-ix/{name}")]);
        site.publish(name, "1.1.0", "*", &[])?;
    }
    let pinned = site.run(&["modules", "pin", "agent-ix/beta"])?;
    assert!(pinned.status.success(), "{pinned:?}");
    let listed = site.run(&["modules", "--outdated", "--json"])?;
    assert!(listed.status.success(), "{listed:?}");
    let rows: Vec<Value> = serde_json::from_slice(&listed.stdout)?;
    let standings: Vec<_> = rows.iter().filter_map(|row| row.get("standing")).collect();
    assert_eq!(standings, [&json!("behind"), &json!("pinned")]);

    let before = versions(&[("alpha", "1.0.0"), ("beta", "1.0.0")]);
    let declined = answer(site.command(&["update", "--modules"]), "n");
    assert!(!declined.status.success(), "{declined:?}");
    assert_eq!(site.active()?, before);
    site.approve(&["update", "--modules"]);
    assert_eq!(
        site.active()?,
        versions(&[("alpha", "1.1.0"), ("beta", "1.0.0")])
    );
    Ok(())
}
