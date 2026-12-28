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
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ix_cli_kit::Outcome;
use ix_marketplace::CatalogSources;
use ix_marketplace::lifecycle::ReceiptId;
use ix_module::manifest::MANIFEST_FILE;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

use approval::{answer, watch};

type Test = Result<(), Box<dyn Error>>;

const IX: &str = env!("CARGO_BIN_EXE_ix");

/// A state root and a local catalog.
struct Site(TempDir);

impl Site {
    fn new() -> Result<Self, Box<dyn Error>> {
        let host = Path::new(IX).parent().ok_or("the host has no directory")?;
        let site = Self(tempfile::tempdir_in(host)?);
        for directory in ["state", "project"] {
            fs::create_dir(site.0.path().join(directory))?;
        }
        CatalogSources::new(site.0.path().join("state/marketplace"))
            .add(package::source(site.0.path())?)?;
        Ok(site)
    }

    /// List one version of `agent-ix/<name>` that admits the hosts in `host`.
    fn publish(&self, name: &str, version: &str, host: &str, needs: &[&str]) -> Test {
        let manifest = manifest(name, version, host);
        let program: (&str, &[u8], u32) = ("bin/run", b"#!/bin/sh\n", 0o500);
        package::publish_files(self.0.path(), &manifest, &[program], needs)?;
        Ok(())
    }

    /// Write one version of `agent-ix/<name>` as a directory that an operator can link.
    fn linkable(&self, name: &str, version: &str) -> Result<PathBuf, Box<dyn Error>> {
        let directory = self.0.path().join(format!("linked-{name}"));
        fs::create_dir_all(directory.join("bin"))?;
        fs::write(directory.join(MANIFEST_FILE), manifest(name, version, "*"))?;
        fs::write(directory.join("bin/run"), "#!/bin/sh\n")?;
        Ok(directory)
    }

    /// Take one version of `agent-ix/<name>` out of the catalog.
    fn withdraw(&self, name: &str, version: &str) -> Test {
        let path = self.0.path().join("ix-index.json");
        let mut index: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let entries = index
            .get_mut("entries")
            .and_then(Value::as_array_mut)
            .ok_or("no entries")?;
        let count = entries.len();
        entries.retain(|entry| {
            entry.get("name") != Some(&json!(name)) || entry.get("version") != Some(&json!(version))
        });
        assert_eq!(entries.len() + 1, count);
        fs::write(path, serde_json::to_vec(&index)?)?;
        Ok(())
    }

    /// List a bundle of `alpha` and `beta`, all at one version.
    fn publish_set(&self, version: &str) -> Test {
        for name in ["alpha", "beta"] {
            self.publish(name, version, "*", &[])?;
        }
        let member = |name| {
            format!("{{ module = \"agent-ix/{name}\", kind = \"command\", name = \"{name}\" }}")
        };
        let manifest = format!(
            "manifest_version = 1\nid = \"agent-ix/starter\"\nversion = \"{version}\"\n\
             [compatibility]\nhost = \"*\"\n\
             [[bundles]]\nname = \"starter\"\nmembers = [{}, {}]\n",
            member("alpha"),
            member("beta"),
        );
        let exact = |name| format!("agent-ix/{name}@={version}");
        package::publish_files(
            self.0.path(),
            &manifest,
            &[],
            &[&exact("alpha"), &exact("beta")],
        )?;
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(IX);
        command
            .current_dir(self.0.path().join("project"))
            .env_remove("IX_CONFIG_ROOT")
            .env_remove("IX_APPROVED_RELEASE")
            .env_remove("IX_UPDATE_CHECK")
            .env_remove("CI")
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

    /// The active modules in a scope, which `scope` selects with `--project`.
    fn rows(&self, scope: &[&str]) -> Result<Vec<Value>, Box<dyn Error>> {
        let output = self.run(&[&["modules", "--json"], scope].concat())?;
        assert!(output.status.success(), "{output:?}");
        let mut rows: Vec<Value> = serde_json::from_slice(&output.stdout)?;
        rows.retain(|row| row.get("activation").is_some_and(|id| !id.is_null()));
        Ok(rows)
    }

    /// The version of each active module.
    fn active(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        self.active_in(&[])
    }

    fn active_in(&self, scope: &[&str]) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        let rows = self.rows(scope)?;
        Ok(rows
            .iter()
            .filter_map(|row| {
                let text = |pointer| row.pointer(pointer).and_then(Value::as_str);
                let name = text("/artifact/module")?.strip_prefix("agent-ix/")?;
                Some((name.to_owned(), text("/artifact/version")?.to_owned()))
            })
            .collect())
    }

    /// The receipt of an active module, as an operator types it.
    fn receipt(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let id = json!(format!("agent-ix/{name}"));
        let rows = self.rows(&[])?;
        let row = rows
            .iter()
            .find(|row| row.pointer("/artifact/module") == Some(&id))
            .ok_or("the module is not active")?;
        let receipt = row.get("receipt").ok_or("no receipt")?.clone();
        Ok(serde_json::from_value::<ReceiptId>(receipt)?.to_string())
    }
}

/// A manifest of `agent-ix/<name>` with one command of the same name.
fn manifest(name: &str, version: &str, host: &str) -> String {
    format!(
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
    )
}

/// Terminal text with wrapped lines joined.
fn words(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn versions(rows: &[(&str, &str)]) -> BTreeMap<String, String> {
    rows.iter()
        .map(|(name, version)| ((*name).to_owned(), (*version).to_owned()))
        .collect()
}

#[trace("FR-115-AC-7", "FR-048-AC-13")]
#[test]
fn a_catalog_install_reports_json_after_an_approval_on_the_terminal() -> Test {
    const INSTALL: &[&str] = &["install", "agent-ix/alpha", "--json"];
    const QUESTION: &str = "Install and trust the listed artifacts?";
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;

    let unattended = site.run(INSTALL)?;
    let declined = answer(site.command(INSTALL), "n");
    for (refused, questions) in [(unattended, 0), (declined, 1)] {
        assert_eq!(
            refused.status.code(),
            Some(i32::from(Outcome::Refused.code())),
            "{refused:?}"
        );
        assert!(refused.stdout.is_empty(), "{refused:?}");
        let screen = String::from_utf8(refused.stderr)?;
        assert_eq!(screen.matches(QUESTION).count(), questions, "{screen}");
        assert!(screen.contains("Explicit approval of the exact scoped module plan is required."));
        assert!(site.active()?.is_empty());
    }

    let installed = site.approve(INSTALL);
    let screen = String::from_utf8(installed.stderr)?;
    assert_eq!(screen.matches(QUESTION).count(), 1, "{screen}");
    assert!(!screen.contains('\x1b'), "{screen:?}");
    let report: Value = serde_json::from_slice(&installed.stdout)?;
    assert_eq!(
        String::from_utf8(installed.stdout)?,
        format!("{}\n", ix_cli_kit::json::encode_canonical(&report, false)?)
    );
    assert_eq!(report.pointer("/phase"), Some(&json!("active")));
    assert_eq!(
        report.pointer("/plan/0/module"),
        Some(&json!("agent-ix/alpha"))
    );
    let receipts = report.pointer("/receipts").and_then(Value::as_array);
    assert_eq!(receipts.map(Vec::len), Some(1));
    assert_eq!(site.active()?, versions(&[("alpha", "1.0.0")]));
    Ok(())
}

#[trace("FR-133-AC-6")]
#[test]
fn a_command_that_reads_a_catalog_names_damaged_state_first() -> Test {
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;
    site.publish("beta", "1.0.0", "*", &[])?;
    site.approve(&["install", "agent-ix/alpha"]);
    site.publish("alpha", "1.1.0", "*", &[])?;
    let linked = site.linkable("gamma", "1.0.0")?;
    let linked = linked.to_str().ok_or("the path is not text")?;
    let lockfile = site.0.path().join("module.lock");
    let output = lockfile.to_str().ok_or("the path is not text")?;
    let closure = site.0.path().join("closure.lock");
    let closure = closure.to_str().ok_or("the path is not text")?;
    let locked = site.run(&["modules", "lock", "agent-ix/beta", "--output", closure])?;
    assert!(locked.status.success(), "{locked:?}");

    let refusals = |reason: Option<&str>| -> Test {
        for args in [
            &["install", "agent-ix/beta"][..],
            &["install", "--lock", closure],
            &["link", linked],
            &["link", linked, "--dependency-lock", closure],
            &["modules", "lock", "agent-ix/beta", "--output", output],
            &["update", "--modules"],
            &["modules", "--outdated"],
        ] {
            let refused = site.run(&[&["--diagnostics-format", "json"], args].concat())?;
            assert!(!refused.status.success(), "{args:?}: {refused:?}");
            assert!(refused.stdout.is_empty(), "{args:?}: {refused:?}");
            let records = String::from_utf8(refused.stderr)?;
            let last: Value = serde_json::from_str(records.lines().last().ok_or("no record")?)?;
            assert_eq!(
                last.get("kind"),
                Some(&json!("state_invalid")),
                "{args:?}: {last}"
            );
            if let Some(reason) = reason {
                assert_eq!(last.get("reason"), Some(&json!(reason)), "{args:?}: {last}");
                let remedy = last.get("remedy").and_then(Value::as_str);
                assert!(
                    remedy.is_some_and(|text| text.contains("ix modules repair")),
                    "{args:?}: {last}"
                );
            }
        }
        assert!(!lockfile.try_exists()?);
        Ok(())
    };
    let record = site
        .0
        .path()
        .join("state/module-lifecycle/v1/authority.json");
    fs::remove_file(record.with_extension("lock"))?;
    refusals(Some("authority_lock_missing"))?;
    assert!(site.run(&["modules", "repair"])?.status.success());

    let valid = fs::read(&record)?;
    fs::write(&record, b"{}")?;
    refusals(None)?;
    fs::write(&record, valid)?;
    assert_eq!(site.active()?, versions(&[("alpha", "1.0.0")]));
    site.approve(&["update", "--modules"]);
    assert_eq!(site.active()?, versions(&[("alpha", "1.1.0")]));
    Ok(())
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

#[trace("FR-188-AC-1")]
#[test]
fn a_listed_version_that_needs_a_newer_host_says_so() -> Test {
    let site = Site::new()?;
    for name in ["alpha", "beta", "gamma"] {
        site.publish(name, "1.0.0", "*", &[])?;
        site.approve(&["install", &format!("agent-ix/{name}")]);
    }
    site.publish("alpha", "1.1.0", "*", &[])?;
    site.publish("beta", "1.1.0", ">=99.0.0", &[])?;
    site.publish("gamma", "1.1.0", "*", &["agent-ix/extra"])?;
    site.publish("extra", "1.0.0", ">=99.0.0", &[])?;
    // The answer needs only the catalog, so the packages can be absent.
    for name in ["alpha", "beta", "gamma", "extra"] {
        let version = if name == "extra" { "1.0.0" } else { "1.1.0" };
        fs::remove_file(site.0.path().join(format!("{name}-{version}.tar")))?;
    }

    let text = site.run(&["modules", "--outdated"])?;
    assert!(text.status.success(), "{text:?}");
    assert_eq!(
        String::from_utf8(text.stdout)?.lines().collect::<Vec<_>>(),
        [
            "agent-ix/alpha 1.0.0 -> 1.1.0",
            "agent-ix/beta 1.0.0 -> 1.1.0 needs a newer ix. Run `ix update`.",
            "agent-ix/gamma 1.0.0 -> 1.1.0 needs a newer ix. Run `ix update`.",
        ]
    );
    let listed = site.run(&["modules", "--outdated", "--json"])?;
    let rows: Vec<Value> = serde_json::from_slice(&listed.stdout)?;
    assert_eq!(
        rows.iter()
            .map(|row| row.get("needs_host").and_then(Value::as_str))
            .collect::<Vec<_>>(),
        [None, Some(">=99.0.0"), Some(">=99.0.0")]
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

#[trace("FR-188-AC-2", "FR-188-AC-3")]
#[test]
fn a_failed_update_of_two_modules_leaves_both_earlier_versions() -> Test {
    let site = Site::new()?;
    for name in ["alpha", "beta"] {
        site.publish(name, "1.0.0", "*", &[])?;
        site.approve(&["install", &format!("agent-ix/{name}")]);
        site.publish(name, "1.1.0", "*", &[])?;
    }
    let before = site.rows(&[])?;
    let update = ["update", "--modules"];
    let unchanged = |refused: &Output| -> Test {
        assert!(!refused.status.success(), "{refused:?}");
        assert_eq!(site.rows(&[])?, before);
        Ok(())
    };

    // The first package is present, so only the second one stops the update.
    let package = site.0.path().join("beta-1.1.0.tar");
    let bytes = fs::read(&package)?;
    fs::remove_file(&package)?;
    let missing = answer(site.command(&update), "y");
    unchanged(&missing)?;
    let diagnostic = words(&missing.stderr);
    assert!(
        diagnostic.contains("The locked package is unavailable."),
        "{diagnostic}"
    );
    fs::write(&package, &bytes)?;

    // The approval is recorded, and then the activation cannot be written.
    let scopes = site.0.path().join("state/module-lifecycle/v1/scopes");
    let scope = fs::read_dir(scopes)?.next().ok_or("no scope")??.path();
    let generations = scope.join("generations");
    let mode = |mode| fs::set_permissions(&generations, fs::Permissions::from_mode(mode));
    mode(0o500)?;
    let stopped = answer(site.command(&update), "y");
    mode(0o700)?;
    unchanged(&stopped)?;

    site.approve(&update);
    assert_eq!(
        site.active()?,
        versions(&[("alpha", "1.1.0"), ("beta", "1.1.0")])
    );
    Ok(())
}

#[trace("FR-188-AC-4")]
#[test]
fn modules_that_need_a_pinned_withdrawn_version_stay_and_the_others_update() -> Test {
    let site = Site::new()?;
    for version in ["1.0.0", "1.1.0"] {
        site.publish("base", version, "*", &[])?;
        site.publish("lib", version, "*", &[])?;
        site.publish("solo", version, "*", &[])?;
        site.publish("user", version, "*", &["agent-ix/lib", "agent-ix/base"])?;
        if version == "1.0.0" {
            site.approve(&["install", "agent-ix/user"]);
            site.approve(&["install", "agent-ix/solo"]);
        }
    }
    let pinned = site.run(&["modules", "pin", "agent-ix/lib"])?;
    assert!(pinned.status.success(), "{pinned:?}");
    site.withdraw("lib", "1.0.0")?;
    let kept = ["base", "lib", "user"];
    let receipts = || {
        kept.iter()
            .map(|name| site.receipt(name))
            .collect::<Result<Vec<_>, _>>()
    };
    let before = receipts()?;

    let listed = site.run(&["modules", "--outdated"])?;
    assert_eq!(
        String::from_utf8(listed.stdout)?,
        "agent-ix/lib 1.0.0 pinned
agent-ix/solo 1.0.0 -> 1.1.0
"
    );
    let with_solo = |version| {
        versions(&[
            ("base", "1.0.0"),
            ("lib", "1.0.0"),
            ("solo", version),
            ("user", "1.0.0"),
        ])
    };
    site.approve(&["update", "agent-ix/solo"]);
    assert_eq!(site.active()?, with_solo("1.1.0"));
    site.publish("solo", "1.2.0", "*", &[])?;
    site.approve(&["update", "--modules"]);
    assert_eq!(site.active()?, with_solo("1.2.0"));
    assert_eq!(receipts()?, before);
    Ok(())
}

#[trace("FR-188-AC-2", "FR-187-AC-3")]
#[test]
fn one_approval_moves_the_set_and_the_printed_rollback_restores_it() -> Test {
    for scope in [&[][..], &["--project"]] {
        let site = Site::new()?;
        site.publish_set("1.0.0")?;
        site.approve(&[&["install", "agent-ix/starter"], scope].concat());
        let first = versions(&[("alpha", "1.0.0"), ("beta", "1.0.0"), ("starter", "1.0.0")]);
        assert_eq!(site.active_in(scope)?, first);

        site.publish_set("2.0.0")?;
        let updated = site.approve(&[&["update", "--modules"], scope].concat());
        assert_eq!(
            site.active_in(scope)?,
            versions(&[("alpha", "2.0.0"), ("beta", "2.0.0"), ("starter", "2.0.0")])
        );
        let rows = site.rows(scope)?;
        let mut generations: Vec<_> = rows
            .iter()
            .filter_map(|row| row.pointer("/activation/generation"))
            .collect();
        assert_eq!(generations.len(), 3, "{rows:?}");
        generations.dedup();
        assert_eq!(generations.len(), 1, "{rows:?}");

        // The other scope has no module, so the printed command must select this one.
        let report = String::from_utf8(updated.stdout)?;
        let printed = report
            .lines()
            .find_map(|line| line.trim().strip_prefix("ix "))
            .ok_or("no rollback command")?;
        let command: Vec<_> = printed.split_whitespace().collect();
        assert_eq!(command.first(), Some(&"rollback"));
        site.approve(&command);
        assert_eq!(site.active_in(scope)?, first);
    }
    Ok(())
}

#[trace("FR-187-AC-3")]
#[test]
fn one_uninstall_removes_a_member_with_its_bundle() -> Test {
    let site = Site::new()?;
    site.publish_set("1.0.0")?;
    site.approve(&["install", "agent-ix/starter"]);
    let member = site.receipt("alpha")?;
    let removed = site.approve(&["uninstall", &member]);
    let plan = words(&removed.stderr);
    for name in ["agent-ix/alpha", "agent-ix/starter"] {
        assert!(plan.contains(name), "{plan}");
    }
    assert!(!plan.contains("agent-ix/beta"), "{plan}");
    assert_eq!(site.active()?, versions(&[("beta", "1.0.0")]));

    site.publish_set("2.0.0")?;
    site.approve(&["update", "--modules"]);
    assert_eq!(site.active()?, versions(&[("beta", "2.0.0")]));
    Ok(())
}

#[trace("FR-187-AC-3")]
#[test]
fn a_module_with_its_own_commands_still_keeps_what_it_needs() -> Test {
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;
    site.publish("gamma", "1.0.0", "*", &["agent-ix/alpha"])?;
    site.approve(&["install", "agent-ix/gamma"]);
    let before = site.active()?;
    let refused = answer(site.command(&["uninstall", &site.receipt("alpha")?]), "y");
    assert_eq!(
        refused.status.code(),
        Some(i32::from(Outcome::Refused.code())),
        "{refused:?}"
    );
    assert_eq!(site.active()?, before);
    assert_eq!(before.len(), 2);
    Ok(())
}

#[trace("FR-187-AC-2", "FR-060-AC-7")]
#[test]
fn an_approval_in_advance_covers_neither_a_directory_nor_a_registered_catalog() -> Test {
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;
    let directory = site.linkable("alpha", "1.0.0")?;
    let directory = directory.to_str().ok_or("path")?;
    let install = ["install", "agent-ix/alpha"];
    // The setting names a release, but nothing fixes the content of a registered source.
    for (args, release) in [
        (&install[..], "agent-ix/alpha@1.0.1"),
        (&install, "agent-ix/beta@1.0.0"),
        (&install, "agent-ix/alpha@1.0.0"),
        (&["link", directory], "agent-ix/alpha@1.0.0"),
    ] {
        let refused = site
            .command(&[&["--diagnostics-format=json"], args].concat())
            .env("IX_APPROVED_RELEASE", release)
            .stdin(Stdio::null())
            .output()?;
        assert!(!refused.status.success(), "{args:?} {release}: {refused:?}");
        let diagnostics = String::from_utf8(refused.stderr)?;
        let last: Value = serde_json::from_str(diagnostics.lines().last().ok_or("no error")?)?;
        assert_eq!(
            last.get("kind"),
            Some(&json!("approval_required")),
            "{args:?} {release}"
        );
        assert_eq!(site.active()?, BTreeMap::new(), "{args:?} {release}");
    }

    // The directory is refused for its missing approval, not for its content.
    site.approve(&["link", directory]);
    assert_eq!(site.active()?, versions(&[("alpha", "1.0.0")]));
    Ok(())
}

/// The version of each module in a lockfile.
fn locked(bytes: &[u8]) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let lock: Value = serde_json::from_slice(bytes)?;
    let artifacts = lock.get("artifacts").and_then(Value::as_array);
    artifacts
        .ok_or("no artifacts")?
        .iter()
        .map(|item| {
            let field = |name| item.pointer(name).and_then(Value::as_str);
            let module = field("/artifact/module").ok_or("no module")?;
            let version = field("/artifact/version").ok_or("no version")?;
            Ok((module.replace("agent-ix/", ""), version.to_owned()))
        })
        .collect()
}

#[trace("FR-115-AC-8", "FR-086-AC-1", "FR-086-AC-2")]
#[test]
fn a_written_lock_installs_the_locked_versions_after_a_newer_release() -> Test {
    let site = Site::new()?;
    site.publish("beta", "1.0.0", "*", &[])?;
    site.publish("alpha", "1.0.0", "*", &["agent-ix/beta"])?;
    let file = site.0.path().join("project/ix.lock");
    let lock = |output: &str, scope: &[&str]| {
        let args = ["modules", "lock", "agent-ix/alpha", "--output", output];
        site.run(&[&args[..], scope].concat())
    };
    let written = lock("ix.lock", &[])?;
    assert!(written.status.success(), "{written:?}");
    let first = fs::read(&file)?;
    assert_eq!(
        locked(&first)?,
        versions(&[("alpha", "1.0.0"), ("beta", "1.0.0")])
    );
    assert!(lock("again.lock", &[])?.status.success());
    assert_eq!(fs::read(site.0.path().join("project/again.lock"))?, first);
    assert_eq!(site.active()?, BTreeMap::new());
    let trust: Value =
        serde_json::from_slice(&site.run(&["modules", "authority", "--json"])?.stdout)?;
    assert_eq!(trust.get("trust"), Some(&json!([])));

    // Installation still needs an approval, and a newer release does not move the lock.
    site.publish("beta", "1.1.0", "*", &[])?;
    let install = ["install", "--lock", "ix.lock"];
    assert!(!site.run(&install)?.status.success());
    assert_eq!(site.active()?, BTreeMap::new());
    site.approve(&install);
    assert_eq!(
        site.active()?,
        versions(&[("alpha", "1.0.0"), ("beta", "1.0.0")])
    );

    // A lock of another scope and other content stay unchanged.
    assert!(!lock("ix.lock", &["--project"])?.status.success());
    assert_eq!(fs::read(&file)?, first);
    assert!(lock("ix.lock", &[])?.status.success());
    assert_eq!(
        locked(&fs::read(&file)?)?,
        versions(&[("alpha", "1.0.0"), ("beta", "1.1.0")])
    );
    fs::write(&file, "notes")?;
    assert!(!lock("ix.lock", &[])?.status.success());
    assert_eq!(fs::read(&file)?, b"notes");
    Ok(())
}

#[trace("FR-187-AC-2")]
#[test]
fn a_malformed_unattended_setting_is_refused() -> Test {
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;
    for malformed in ["", "agent-ix/alpha", "agent-ix/alpha@*"] {
        let refused = site
            .command(&["--diagnostics-format=json", "install", "agent-ix/alpha"])
            .env("IX_APPROVED_RELEASE", malformed)
            .stdin(Stdio::null())
            .output()?;
        assert!(!refused.status.success(), "{malformed:?}: {refused:?}");
        let diagnostics = String::from_utf8(refused.stderr)?;
        let last: Value = serde_json::from_str(diagnostics.lines().last().ok_or("no error")?)?;
        assert_eq!(
            last.get("kind"),
            Some(&json!("catalog_selection_invalid")),
            "{malformed:?}"
        );
        assert_eq!(site.active()?, BTreeMap::new(), "{malformed:?}");
    }
    Ok(())
}

/// The modules of the bundled starter set.
const TOOLS: [&str; 3] = ["flow", "quire", "quoin"];

/// A host with `ix-catalog` beside it and a fresh state, as after unpacking a download.
struct Download<'a> {
    site: &'a Site,
    state: PathBuf,
}

/// What `ix` reports about its modules, and its trust decisions.
#[derive(Debug, PartialEq)]
struct Reported {
    modules: Value,
    authority: Value,
}

impl<'a> Download<'a> {
    /// Carry version 1.0.0 of `agent-ix/starter`, which also needs `extra`.
    fn new(site: &'a Site, extra: &[&str]) -> Result<Self, Box<dyn Error>> {
        let download = Self {
            site,
            state: site.0.path().join("fresh"),
        };
        fs::create_dir(site.0.path().join("distribution"))?;
        fs::create_dir(&download.state)?;
        if fs::hard_link(IX, download.host()).is_err() {
            fs::copy(IX, download.host())?;
        }
        download.replace("1.0.0", extra)?;
        Ok(download)
    }

    /// Carry only this version of the set, as after unpacking another download.
    fn replace(&self, version: &str, extra: &[&str]) -> Test {
        if self.catalog().exists() {
            fs::remove_dir_all(self.catalog())?;
        }
        fs::create_dir(self.catalog())?;
        for name in TOOLS {
            self.carry(name, version, "")?;
        }
        let members = TOOLS.map(|name| {
            format!("{{ module = \"agent-ix/{name}\", kind = \"command\", name = \"{name}\" }}")
        });
        let starter = format!(
            "manifest_version = 1\nid = \"agent-ix/starter\"\nversion = \"{version}\"\n\
             [compatibility]\nhost = \"*\"\n\
             [[bundles]]\nname = \"starter\"\nmembers = [{}]\n",
            members.join(", ")
        );
        let exact = TOOLS.map(|name| format!("agent-ix/{name}@={version}"));
        let needs: Vec<_> = exact.iter().map(String::as_str).collect();
        package::publish_files(
            &self.catalog(),
            &starter,
            &[],
            &[&needs[..], extra].concat(),
        )?;
        Ok(())
    }

    fn host(&self) -> PathBuf {
        self.site.0.path().join("distribution/ix")
    }

    fn catalog(&self) -> PathBuf {
        self.host().with_file_name("ix-catalog")
    }

    /// Add one version of a tool, whose program ends with `comment`.
    fn carry(&self, name: &str, version: &str, comment: &str) -> Test {
        let program = format!("#!/bin/sh\necho \"{name} {version} $1\"\n{comment}");
        package::publish_files(
            &self.catalog(),
            &manifest(name, version, "*"),
            &[("bin/run", program.as_bytes(), 0o500)],
            &[],
        )?;
        Ok(())
    }

    /// A command without a terminal.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.host());
        command
            .current_dir(self.site.0.path().join("project"))
            .env_remove("IX_CONFIG_ROOT")
            .env_remove("IX_APPROVED_RELEASE")
            .env("IX_UPDATE_CHECK", "false")
            .env("IX_OFFICIAL_CATALOG", "on")
            .arg("--config-root")
            .arg(&self.state)
            .args(args)
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        Ok(self.command(args).output()?)
    }

    fn install(&self, release: &str) -> Result<Output, Box<dyn Error>> {
        let mut command = self.command(&SETUP);
        Ok(command.env("IX_APPROVED_RELEASE", release).output()?)
    }

    fn reported(&self) -> Result<Reported, Box<dyn Error>> {
        let json = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
            Ok(serde_json::from_slice(&self.run(args)?.stdout)?)
        };
        Ok(Reported {
            modules: json(&["modules", "--json"])?,
            authority: json(&["modules", "authority", "--json"])?,
        })
    }

    /// The receipt of an active module, as an operator types it.
    fn receipt(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let id = json!(format!("agent-ix/{name}"));
        let modules = self.reported()?.modules;
        let receipt = modules
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row.pointer("/artifact/module") == Some(&id))
            .and_then(|row| row.get("receipt"))
            .ok_or("the module is not installed")?;
        Ok(serde_json::from_value::<ReceiptId>(receipt.clone())?.to_string())
    }

    fn approve(&self, args: &[&str]) {
        let output = answer(self.command(args), "y");
        assert!(output.status.success(), "{output:?}");
    }

    /// Change the entry of one module in the index that the download carries.
    fn edit(&self, name: &str, change: impl FnOnce(&mut Value)) -> Test {
        let path = self.catalog().join("ix-index.json");
        let mut index: Value = serde_json::from_slice(&fs::read(&path)?)?;
        index
            .get_mut("entries")
            .and_then(Value::as_array_mut)
            .and_then(|entries| {
                let mut entries = entries.iter_mut();
                entries.find(|entry| entry.get("name") == Some(&json!(name)))
            })
            .map(change)
            .ok_or("the module is not listed")?;
        fs::write(path, index.to_string())?;
        Ok(())
    }

    fn assert_tools_answer(&self) -> Test {
        for name in TOOLS {
            let answer = self.run(&[name, "--version"])?;
            assert!(answer.status.success(), "{answer:?}");
            assert_eq!(
                String::from_utf8(answer.stdout)?,
                format!("{name} 1.0.0 --version\n")
            );
        }
        Ok(())
    }

    /// The trust decisions and their registrations, without the root that holds them.
    fn decisions(&self) -> Result<Value, Box<dyn Error>> {
        let file = self.state.join("module-lifecycle/v1/authority.json");
        let mut record: Value = serde_json::from_slice(&fs::read(file)?)?;
        record
            .as_object_mut()
            .and_then(|record| record.remove("root"))
            .ok_or("no root")?;
        Ok(record)
    }

    /// Assert that `args` with `release` approved in advance is refused without an effect.
    fn assert_refused(&self, args: &[&str], release: &str) -> Test {
        let before = self.reported()?;
        let refused = self
            .command(&[&["--diagnostics-format=json"], args].concat())
            .env("IX_APPROVED_RELEASE", release)
            .output()?;
        assert_eq!(
            refused.status.code(),
            Some(i32::from(Outcome::Refused.code())),
            "{args:?} {release}: {refused:?}"
        );
        let diagnostics = String::from_utf8(refused.stderr)?;
        let last: Value = serde_json::from_str(diagnostics.lines().last().ok_or("no error")?)?;
        assert_eq!(
            last.get("kind"),
            Some(&json!("approval_required")),
            "{args:?} {release}"
        );
        assert_eq!(self.reported()?, before, "{args:?} {release}");
        Ok(())
    }
}

const SETUP: [&str; 3] = ["install", "agent-ix/starter", "--offline"];
const STARTER: &str = "agent-ix/starter@1.0.0";

#[trace("FR-187-AC-1", "FR-186-AC-6")]
#[test]
fn the_bundled_starter_set_installs_without_a_network() -> Test {
    let site = Site::new()?;
    let download = Download::new(&site, &[])?;
    let found = download.run(&["search", "starter", "--offline", "--json"])?;
    let rows: Value = serde_json::from_slice(&found.stdout)?;
    assert_eq!(rows.pointer("/0/origin"), Some(&json!("bundled")));
    let installed = answer(download.command(&SETUP), "y");
    assert!(installed.status.success(), "{installed:?}");
    download.assert_tools_answer()
}

#[trace("FR-187-AC-1", "FR-187-AC-2", "FR-060-AC-11", "FR-133-AC-1")]
#[test]
fn the_exact_bundled_release_installs_without_a_terminal() -> Test {
    let site = Site::new()?;
    let mut download = Download::new(&site, &[])?;
    let installed = download
        .command(&SETUP)
        .env("IX_APPROVED_RELEASE", STARTER)
        .output()?;
    assert!(installed.status.success(), "{installed:?}");
    let plan = words(&installed.stderr);
    for name in TOOLS {
        assert!(plan.contains(&format!("agent-ix/{name} 1.0.0")), "{plan}");
    }
    assert!(!plan.contains("Install and trust"), "{plan}");
    download.assert_tools_answer()?;
    let unattended = download.decisions()?;

    // An operator at a terminal records the same decisions for the same download.
    download.state = site.0.path().join("attended");
    fs::create_dir(&download.state)?;
    let installed = answer(download.command(&SETUP), "y");
    assert!(installed.status.success(), "{installed:?}");
    assert_eq!(download.decisions()?, unattended);
    let count = |pointer| {
        let decisions = unattended.pointer(pointer);
        decisions.and_then(|value| {
            let list = value.as_array().map(Vec::len);
            list.or_else(|| value.as_object().map(serde_json::Map::len))
        })
    };
    assert_eq!(count("/trust"), Some(4));
    assert_eq!(count("/registrations"), Some(4));
    Ok(())
}

#[trace("FR-187-AC-2", "FR-060-AC-11")]
#[test]
fn an_approval_in_advance_covers_only_the_named_release_of_the_bundled_catalog() -> Test {
    let site = Site::new()?;
    let download = Download::new(&site, &[])?;
    for other in ["agent-ix/starter@1.0.1", "agent-ix/flow@1.0.0"] {
        download.assert_refused(&SETUP, other)?;
    }
    let lock = |modules: &[&str]| -> Test {
        let output = ["--output", "ix.lock", "--offline"];
        let locked = download.run(&[&["modules", "lock"], modules, &output[..]].concat())?;
        assert!(locked.status.success(), "{locked:?}");
        Ok(())
    };
    let install_lock = ["install", "--lock", "ix.lock", "--offline"];
    lock(&["agent-ix/starter", "agent-ix/flow"])?;
    download.assert_refused(&install_lock, STARTER)?;

    // The index still lists the member, but the download has no package for it.
    let package = download.catalog().join("quoin-1.0.0.tar");
    let kept = package.with_extension("kept");
    fs::rename(&package, &kept)?;
    download.assert_refused(&SETUP, STARTER)?;
    fs::rename(&kept, &package)?;

    // The lock names other content than this download carries for the same version.
    lock(&["agent-ix/starter"])?;
    let index = download.catalog().join("ix-index.json");
    let original = fs::read(&index)?;
    let mut changed: Value = serde_json::from_slice(&original)?;
    changed
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or("no entries")?
        .retain(|entry| entry.get("name") != Some(&json!("quoin")));
    fs::write(&index, changed.to_string())?;
    download.carry("quoin", "1.0.0", "# rebuilt\n")?;
    download.assert_refused(&install_lock, STARTER)?;

    // The rebuilt set itself is what this download carries.
    let installed = download
        .command(&SETUP)
        .env("IX_APPROVED_RELEASE", STARTER)
        .output()?;
    assert!(installed.status.success(), "{installed:?}");
    Ok(())
}

#[trace("FR-187-AC-2", "FR-060-AC-12")]
#[test]
fn an_approval_in_advance_changes_no_installed_set() -> Test {
    let site = Site::new()?;
    let download = Download::new(&site, &[])?;
    let first = download.install(STARTER)?;
    assert!(first.status.success(), "{first:?}");
    let installed = download.reported()?;
    let again = download.install(STARTER)?;
    assert!(again.status.success(), "{again:?}");
    assert_eq!(download.reported()?, installed);

    // Another download brings a newer version, and then the older one again.
    const NEWER: &str = "agent-ix/starter@2.0.0";
    download.replace("2.0.0", &[])?;
    download.assert_refused(&SETUP, NEWER)?;
    download.assert_tools_answer()?;
    download.approve(&SETUP);
    download.replace("1.0.0", &[])?;
    download.assert_refused(&SETUP, STARTER)?;

    // A removed member stays removed.
    download.replace("2.0.0", &[])?;
    download.approve(&["uninstall", &download.receipt("flow")?]);
    download.assert_refused(&SETUP, NEWER)?;
    Ok(())
}

#[trace("FR-187-AC-2", "FR-060-AC-12")]
#[test]
fn an_approval_in_advance_restores_no_revoked_trust() -> Test {
    let site = Site::new()?;
    let download = Download::new(&site, &[])?;
    let installed = download.install(STARTER)?;
    assert!(installed.status.success(), "{installed:?}");
    let modules = download.reported()?.modules;
    let quoin = modules
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row.pointer("/artifact/module") == Some(&json!("agent-ix/quoin")))
        .and_then(|row| row.pointer("/artifact/digest"))
        .and_then(Value::as_str)
        .ok_or("no digest")?;
    download.approve(&["modules", "revoke", "--artifact", quoin]);
    download.assert_refused(&SETUP, STARTER)?;
    assert!(!download.run(&["quoin", "--version"])?.status.success());

    // The decision also holds after the whole set is removed, and in another scope.
    for name in ["quoin", "quire", "flow"] {
        download.approve(&["uninstall", &download.receipt(name)?]);
    }
    assert_eq!(download.reported()?.modules, json!([]));
    download.assert_refused(&SETUP, STARTER)?;
    download.assert_refused(&[&SETUP[..], &["--project"]].concat(), STARTER)?;

    // An operator at a terminal can trust the set again.
    download.approve(&SETUP);
    download.assert_tools_answer()
}

#[trace("FR-060-AC-12")]
#[test]
fn an_approval_in_advance_takes_no_command_of_another_module() -> Test {
    let site = Site::new()?;
    let download = Download::new(&site, &[])?;
    let directory = site.linkable("alpha", "1.0.0")?;
    let own = manifest("alpha", "1.0.0", "*").replace("root = \"alpha\"", "root = \"quoin\"");
    fs::write(directory.join(MANIFEST_FILE), own)?;
    download.approve(&["link", directory.to_str().ok_or("path")?]);
    download.assert_refused(&SETUP, STARTER)
}

#[trace("FR-187-AC-2", "FR-060-AC-13", "FR-133-AC-1")]
#[test]
fn an_approval_in_advance_covers_only_verified_packages_and_locks() -> Test {
    let site = Site::new()?;
    let download = Download::new(&site, &[])?;
    let package = download.catalog().join("quoin-1.0.0.tar");
    let original = fs::read(&package)?;
    fs::write(&package, [&original[..], b"\0"].concat())?;
    download.assert_refused(&SETUP, STARTER)?;
    fs::write(&package, original)?;

    // The lock adds a carried module that the approved release does not need.
    download.carry("extra", "1.0.0", "")?;
    let file = site.0.path().join("project/ix.lock");
    let lock = |module: &str| -> Result<Value, Box<dyn Error>> {
        let args = [
            "modules",
            "lock",
            module,
            "--output",
            "ix.lock",
            "--offline",
        ];
        let locked = download.run(&args)?;
        assert!(locked.status.success(), "{locked:?}");
        Ok(serde_json::from_slice(&fs::read(&file)?)?)
    };
    let extra = lock("agent-ix/extra")?;
    let extra = extra.pointer("/artifacts/0").ok_or("no extra")?.clone();
    let exact = lock("agent-ix/starter")?;
    let node = |lock: &Value, name: &str| {
        let id = json!(format!("agent-ix/{name}"));
        let nodes = lock.get("artifacts").and_then(Value::as_array);
        nodes.and_then(|nodes| {
            let mut nodes = nodes.iter();
            nodes.position(|node| node.pointer("/artifact/module") == Some(&id))
        })
    };
    let starter = node(&exact, "starter").ok_or("no starter")?;
    let quoin = node(&exact, "quoin").ok_or("no quoin")?;
    let mut widened = exact.clone();
    let list = |lock: &mut Value, pointer: String, change: &dyn Fn(&mut Vec<Value>)| {
        let list = lock.pointer_mut(&pointer).and_then(Value::as_array_mut);
        list.map(change).ok_or("no list")
    };
    list(
        &mut widened,
        format!("/artifacts/{starter}/dependencies"),
        &|needs| {
            needs.insert(0, json!("agent-ix/extra"));
        },
    )?;
    list(&mut widened, "/artifacts".to_owned(), &|nodes| {
        nodes.insert(0, extra.clone());
    })?;
    let mut renamed = exact.clone();
    *renamed
        .pointer_mut(&format!("/artifacts/{quoin}/contributions/0/name"))
        .ok_or("no contribution")? = json!("other");
    let install = ["install", "--lock", "ix.lock", "--offline"];
    for changed in [widened, renamed] {
        fs::write(&file, changed.to_string())?;
        download.assert_refused(&install, STARTER)?;
    }

    // The index promises a command that the package does not have.
    download.edit("quoin", |entry| {
        if let Some(name) = entry.pointer_mut("/release/contributions/0/name") {
            *name = json!("other");
        }
    })?;
    lock("agent-ix/quoin")?;
    download.assert_refused(&install, "agent-ix/quoin@1.0.0")
}

#[trace("FR-187-AC-1", "FR-187-AC-2")]
#[test]
fn an_online_setup_without_a_terminal_uses_the_download_when_no_index_answers() -> Test {
    let site = Site::new()?;
    let download = Download::new(&site, &[])?;
    let installed = download
        .command(&["install", "agent-ix/starter"])
        .env("IX_APPROVED_RELEASE", STARTER)
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .output()?;
    assert!(installed.status.success(), "{installed:?}");
    download.assert_tools_answer()
}

#[trace("FR-187-AC-2", "FR-060-AC-11")]
#[test]
fn an_approval_in_advance_covers_no_dependency_from_a_registered_source() -> Test {
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;
    let download = Download::new(&site, &["agent-ix/alpha"])?;
    CatalogSources::new(download.state.join("marketplace")).add(package::source(site.0.path())?)?;
    let refreshed = download.run(&["marketplace", "refresh", "--source", "fixture"])?;
    assert!(refreshed.status.success(), "{refreshed:?}");
    download.assert_refused(&SETUP, STARTER)?;

    // The plan is refused for its missing approval, not for its content.
    let installed = answer(download.command(&SETUP), "y");
    assert!(installed.status.success(), "{installed:?}");
    Ok(())
}

#[trace("FR-187-AC-4")]
#[test]
fn a_standalone_program_is_reported_and_left_unchanged() -> Test {
    let site = Site::new()?;
    let tools: PathBuf = site.0.path().join("tools");
    fs::create_dir(&tools)?;
    let program = tools.join("quoin");
    fs::write(&program, "standalone\n")?;
    let found = format!(
        "quoin is already installed at {} and is left unchanged.",
        program.display()
    );
    for (name, reported) in [("quoin", true), ("quire", false)] {
        let directory = site.linkable(name, "1.0.0")?;
        let mut command = site.command(&["link", directory.to_str().ok_or("path")?]);
        command.env("PATH", &tools);
        let output = answer(command, "y");
        assert!(output.status.success(), "{output:?}");
        let plan = words(&output.stderr);
        assert_eq!(plan.contains(&found), reported, "{plan}");
        assert_eq!(plan.contains("is already installed at"), reported, "{plan}");
    }
    assert_eq!(fs::read(&program)?, b"standalone\n");
    assert_eq!(fs::read_dir(&tools)?.count(), 1);
    Ok(())
}

#[trace("FR-188-AC-6")]
#[test]
fn the_notice_uses_the_cached_catalog_and_only_an_interactive_terminal() -> Test {
    let site = Site::new()?;
    site.publish("alpha", "1.0.0", "*", &[])?;
    site.approve(&["install", "agent-ix/alpha"]);
    site.publish("alpha", "1.1.0", "*", &[])?;
    let refreshed = site.run(&["marketplace", "refresh"])?;
    assert!(refreshed.status.success(), "{refreshed:?}");
    let text = "Installed modules with a newer version: 1.";
    let searched = watch(site.command(&["search", "alpha"]));
    assert!(words(&searched.stderr).contains(text), "{searched:?}");
    // A read of the source would now fail, and the notice would not appear.
    fs::remove_file(site.0.path().join("ix-index.json"))?;
    let offline = watch(site.command(&["search", "alpha", "--offline"]));
    assert!(offline.status.success(), "{offline:?}");
    assert!(!words(&offline.stderr).contains(text), "{offline:?}");

    let list = ["marketplace", "list"];
    let shown = watch(site.command(&list));
    assert!(shown.status.success(), "{shown:?}");
    let notice = words(&shown.stderr);
    assert!(notice.contains(text), "{notice}");
    assert!(notice.contains("ix update --modules"), "{notice}");

    for (name, value) in [("CI", "1"), ("IX_UPDATE_CHECK", "false")] {
        let mut command = site.command(&list);
        command.env(name, value);
        let quiet = watch(command);
        assert!(quiet.status.success(), "{quiet:?}");
        assert!(!words(&quiet.stderr).contains(text), "{name}: {quiet:?}");
    }
    let piped = site.run(&list)?;
    assert!(piped.status.success(), "{piped:?}");
    assert!(!words(&piped.stderr).contains(text), "{piped:?}");

    // Automatic installation covers `ix` alone, so the module only gets the notice.
    let mut automatic = site.command(&list);
    automatic.env("IX_UPDATE_AUTO_INSTALL", "true");
    let noticed = watch(automatic);
    assert!(words(&noticed.stderr).contains(text), "{noticed:?}");
    assert_eq!(site.active()?, versions(&[("alpha", "1.0.0")]));
    Ok(())
}
