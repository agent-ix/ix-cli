// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Operator approval, trust and grants through the built host (FR-133).
//!
//! `cargo test -p ix` builds the `module-fixture` example that these modules run.
#![cfg(unix)]
#![allow(clippy::panic, clippy::unwrap_used)]

#[path = "support/approval.rs"]
mod approval;
#[path = "support/package.rs"]
mod package;
#[path = "authority/reopened.rs"]
mod reopened;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ix_marketplace::lifecycle::{
    Authority, AuthorityStore, ContributionBinding, LifecycleCode, ReceiptId,
};
use ix_marketplace::{CatalogSources, InstallScope};
use ix_module::protocol::{Operation, OperationName};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

use approval::answer;

const DEMO: &str = "agent-ix/demo-tools";
const EXTRA: &str = "agent-ix/extra";
const PARTNER: &str = "partner/linked";
const AUDIENCE: &str = "https://catalog.example";
const GRANT: &[&str] = &[
    "modules",
    "grant",
    DEMO,
    "demo",
    "inspect",
    "--operation",
    "fixture.lookup@1",
    "--audience",
    AUDIENCE,
    "--secret",
    "service-token",
];

fn manifest(id: &str, root: &str) -> String {
    format!(
        r#"
        manifest_version = 1
        id = "{id}"
        version = "1.0.0"
        [compatibility]
        host = "*"
        protocols = [1]
        [[commands]]
        root = "{root}"
        [[commands.routes]]
        path = ["inspect"]
        help = "Inspect"
        executable = {{ entrypoint = "bin/demo", mode = "structured" }}
        [[commands.routes.arguments]]
        name = "scenario"
        kind = "positional"
        help = "Scenario"
        [[commands.routes]]
        path = ["export"]
        help = "Export"
        executable = {{ entrypoint = "bin/demo", mode = "passthrough" }}
        [[secrets]]
        name = "service-token"
        description = "Service credential"
        "#
    )
}

/// A state root and one working directory with a local catalog.
struct Site {
    directory: TempDir,
}

impl Site {
    fn new() -> Self {
        let host = Path::new(env!("CARGO_BIN_EXE_ix"));
        let site = Self {
            directory: tempfile::tempdir_in(host.parent().unwrap()).unwrap(),
        };
        fs::create_dir(site.path("work")).unwrap();
        fs::create_dir(site.state()).unwrap();
        CatalogSources::new(site.state().join("marketplace"))
            .add(package::source(site.directory.path()).unwrap())
            .unwrap();
        site
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn state(&self) -> PathBuf {
        self.path("state")
    }

    fn publish(&self, id: &str, root: &str, dependencies: &[&str]) {
        let manifest = manifest(id, root);
        package::publish(
            self.directory.path(),
            &executable(),
            &manifest,
            dependencies,
        )
        .unwrap();
    }

    /// Write a module directory for `id` that an operator can link.
    fn module(&self, name: &str, id: &str, root: &str) -> PathBuf {
        let directory = self.path(name);
        fs::create_dir_all(directory.join("bin")).unwrap();
        fs::hard_link(executable(), directory.join("bin/demo")).unwrap();
        fs::write(directory.join("ix-module.toml"), manifest(id, root)).unwrap();
        directory
    }

    /// Prepare `id` and return the command that installs it in this build.
    ///
    /// The default build installs nothing from a catalog, so it links a directory.
    fn installable(&self, id: &str, root: &str) -> [String; 2] {
        if cfg!(feature = "catalog-writer") {
            self.publish(id, root, &[]);
            return ["install".to_owned(), id.to_owned()];
        }
        let directory = self.module(&format!("source-{root}"), id, root);
        ["link".to_owned(), directory.to_str().unwrap().to_owned()]
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        command
            .env_remove("IX_CONFIG_ROOT")
            .env("IX_OFFICIAL_CATALOG", "off")
            .current_dir(self.path("work"))
            .arg("--config-root")
            .arg(self.state())
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).stdin(Stdio::null()).output().unwrap()
    }

    /// Run without a terminal and return the diagnostic records of the refusal.
    fn refused(&self, args: &[&str]) -> Vec<Value> {
        let output = self.run(&[&["--diagnostics-format", "json"], args].concat());
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Requires a presented plan followed by the approval refusal.
    fn unapproved(&self, args: &[&str], plan: &str) -> String {
        let records = self.refused(args);
        let [presented, error] = records.as_slice() else {
            panic!("{records:?}");
        };
        assert_eq!(presented.get("kind"), Some(&json!(plan)));
        assert_eq!(error.get("kind"), Some(&json!("approval_required")));
        let message = presented.get("message").and_then(Value::as_str).unwrap();
        message.to_owned()
    }

    fn approve(&self, args: &[&str]) {
        let output = answer(self.command(args), "y");
        assert!(output.status.success(), "{output:?}");
    }

    fn authority(&self) -> Value {
        let output = self.run(&["modules", "authority", "--json"]);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn record(&self) -> PathBuf {
        self.state().join("module-lifecycle/v1/authority.json")
    }
}

fn executable() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_ix")).with_file_name("examples/module-fixture")
}

fn last_kind(records: &[Value]) -> Option<&str> {
    records.last()?.get("kind")?.as_str()
}

fn trust_ids(authority: &Value) -> Vec<u64> {
    let trust = authority.get("trust").and_then(Value::as_array).unwrap();
    trust
        .iter()
        .map(|item| item.get("id").and_then(Value::as_u64).unwrap())
        .collect()
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to install a module with its dependency"
)]
#[trace("FR-133-AC-1", "FR-115-AC-2", "FR-131-AC-1", "FR-131-AC-4")]
fn an_approved_install_trusts_every_planned_artifact_and_dispatches_it() {
    let site = Site::new();
    site.publish(DEMO, "demo", &[EXTRA]);
    site.publish(EXTRA, "extra", &[]);
    let origin = json!({"kind": "catalog"});
    check_approved_install(
        &site,
        &["install", DEMO],
        &[(DEMO, "demo"), (EXTRA, "extra")],
        ("catalog fixture", &origin),
    );
}

#[test]
#[trace("FR-133-AC-1", "FR-131-AC-1", "FR-131-AC-4")]
fn an_approved_link_trusts_its_artifact_and_dispatches_it() {
    let site = Site::new();
    let directory = site.module("linked", DEMO, "demo").canonicalize().unwrap();
    let directory = directory.to_str().unwrap();
    let origin = json!({"kind": "link", "directory": directory});
    check_approved_install(
        &site,
        &["link", directory],
        &[(DEMO, "demo")],
        (directory, &origin),
    );
}

/// Approve `install` once and require trust and dispatch for exactly `modules`.
///
/// `source` and `origin` are the presented and the recorded provenance.
fn check_approved_install(
    site: &Site,
    install: &[&str],
    modules: &[(&str, &str)],
    (source, origin): (&str, &Value),
) {
    let report = site.unapproved(install, "module_install_plan");
    for (module, _) in modules {
        assert!(
            report.contains(&format!("{module} 1.0.0 from {source}")),
            "{report}"
        );
    }
    assert_eq!(
        report.matches("newly trusted").count(),
        modules.len(),
        "{report}"
    );
    let declined = answer(site.command(install), "n");
    assert!(!declined.status.success());
    assert!(!site.record().exists());

    site.approve(install);
    let approved = site.authority();
    let ids: Vec<_> = (1..).take(modules.len()).collect();
    assert_eq!(trust_ids(&approved), ids);
    for decision in approved.get("trust").and_then(Value::as_array).unwrap() {
        assert_eq!(decision.get("project"), Some(&Value::Null));
        assert_eq!(decision.get("origin"), Some(origin));
    }
    site.approve(install);
    assert_eq!(site.authority(), approved);

    for (_, root) in modules {
        let exported = site.run(&[root, "export", "exit", "7"]);
        assert_eq!(exported.status.code(), Some(7), "{exported:?}");
    }
    let inspected = site.run(&["demo", "inspect", "partial"]);
    assert_eq!(inspected.stdout, b"null\n", "{inspected:?}");

    let valid = fs::read(site.record()).unwrap();
    fs::write(site.record(), b"{}").unwrap();
    assert_eq!(
        last_kind(&site.refused(&["demo", "export", "exit", "0"])),
        Some("state_invalid")
    );
    for builtin in [&["version"][..], &["--help"], &["completion", "bash"]] {
        assert!(site.run(builtin).status.success(), "{builtin:?}");
    }
    fs::write(site.record(), valid).unwrap();
    let scopes = site.state().join("module-lifecycle/v1/scopes");
    let scope = fs::read_dir(scopes).unwrap().next().unwrap().unwrap();
    fs::write(scope.path().join("current.json"), b"{}").unwrap();
    assert_eq!(
        last_kind(&site.refused(&["demo", "export", "exit", "0"])),
        Some("state_invalid")
    );
    assert!(site.run(&["version"]).status.success());
}

#[test]
#[trace("FR-131-AC-2", "FR-133-AC-1")]
fn a_project_link_dispatches_only_with_project_configuration() {
    let site = Site::new();
    let directory = site.module("linked", EXTRA, "extra");
    site.approve(&["link", directory.to_str().unwrap(), "--project"]);
    let authority = site.authority();
    assert_eq!(
        authority.pointer("/trust/0/project"),
        Some(&json!(site.path("work").canonicalize().unwrap()))
    );
    assert_eq!(
        authority.pointer("/trust/0/origin"),
        Some(&json!({"kind": "link", "directory": directory.canonicalize().unwrap()}))
    );

    let run = &["extra", "export", "exit", "3"];
    assert_eq!(site.run(run).status.code(), Some(3));
    let isolated = site.refused(&[&["--no-project-config"], &run[..]].concat());
    assert_eq!(last_kind(&isolated), Some("command_not_found"));
    let elsewhere = site
        .command(run)
        .current_dir(site.directory.path())
        .output()
        .unwrap();
    assert_ne!(elsewhere.status.code(), Some(3));
}

#[test]
#[trace("FR-133-AC-2", "FR-133-AC-3", "FR-133-AC-4")]
fn grants_need_approval_and_a_declared_active_command() {
    let site = Site::new();
    let demo = site.installable(DEMO, "demo");
    site.approve(&demo.each_ref().map(String::as_str));
    let [action, extra] = &site.installable(EXTRA, "extra");
    site.approve(&[action, extra, "--inactive"]);
    let before = fs::read(site.record()).unwrap();

    let altered = |from: &str, to: &str| -> Vec<Value> {
        let args: Vec<_> = GRANT
            .iter()
            .map(|arg| if *arg == from { to } else { arg })
            .collect();
        site.refused(&args)
    };
    let mut inactive = GRANT.to_vec();
    inactive.splice(2..4, [EXTRA, "extra"]);
    assert_eq!(last_kind(&site.refused(&inactive)), Some("module_inactive"));
    for (from, to) in [
        ("inspect", "absent"),
        ("service-token", "absent"),
        ("fixture.lookup@1", "fixture.lookup@0"),
        ("fixture.lookup@1", "fixture.lookup"),
    ] {
        let records = altered(from, to);
        assert_eq!(records.len(), 1, "{records:?}");
    }
    let report = site.unapproved(GRANT, "module_grant_plan");
    for part in [
        "fixture.lookup@1",
        AUDIENCE,
        "service-token",
        "`demo inspect`",
        DEMO,
    ] {
        assert!(report.contains(part), "{report}");
    }
    assert_eq!(fs::read(site.record()).unwrap(), before);

    site.approve(GRANT);
    let authority = site.authority();
    let grant: &Value = authority.pointer("/grants/0").unwrap();
    let id = grant.get("id").unwrap().to_string();
    assert_eq!(
        grant.pointer("/binding/command"),
        Some(&json!(["demo", "inspect"]))
    );
    assert_eq!(
        grant.pointer("/binding/operation"),
        Some(&json!({"name": "fixture.lookup", "version": 1}))
    );
    let binding = grant.get("binding").unwrap();
    let scope = InstallScope::user(&site.state()).unwrap();
    let store = AuthorityStore::new(&scope);
    let requested: ContributionBinding = ContributionBinding {
        scope,
        module: DEMO.parse().unwrap(),
        receipt: serde_json::from_value(binding.get("receipt").unwrap().clone()).unwrap(),
        activation: serde_json::from_value(binding.get("activation").unwrap().clone()).unwrap(),
        contribution: serde_json::from_value(json!({"kind": "command", "name": "demo"})).unwrap(),
    };
    let operation = Operation {
        name: OperationName::try_new("fixture.lookup").unwrap(),
        version: 1.try_into().unwrap(),
    };
    let operate = || {
        let read = store.read().unwrap();
        read.grant(
            &requested,
            &["demo".to_owned(), "inspect".to_owned()],
            &operation,
        )
        .map(|grant| (grant.audience, grant.secret))
        .map_err(|error| error.code())
    };
    assert_eq!(
        operate(),
        Ok((
            AUDIENCE.to_owned(),
            Some("mod-8-agent-ix-demo-tools.service-token".to_owned())
        ))
    );

    let granted = fs::read(site.record()).unwrap();
    let revoke = &["modules", "revoke", "--grant", id.as_str()];
    site.unapproved(revoke, "module_revocation_plan");
    let unmatched = site.run(&["modules", "revoke", "--source", "absent"]);
    assert_eq!(
        unmatched.stdout,
        b"Withdrew 0 trust decisions and 0 grants\n"
    );
    assert_eq!(fs::read(site.record()).unwrap(), granted);

    site.approve(revoke);
    let revoked = site.authority();
    assert_eq!(revoked.get("grants"), Some(&json!([])));
    assert_eq!(revoked.get("trust"), authority.get("trust"));
    assert_eq!(operate(), Err(LifecycleCode::CapabilityDenied));
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to install a published package"
)]
#[trace("FR-138-AC-2", "FR-131-AC-1", "FR-133-AC-1")]
fn a_module_packaged_by_its_author_installs_and_runs_through_the_command() {
    const PACKAGED: &str = "acme/packaged";
    let site = Site::new();
    site.publish(DEMO, "demo", &[]);
    let author = site.path("author");
    fs::create_dir_all(author.join("bin")).unwrap();
    fs::hard_link(executable(), author.join("bin/demo")).unwrap();
    fs::write(
        author.join("ix-module.toml"),
        manifest(PACKAGED, "packaged"),
    )
    .unwrap();
    let out = site.path("out");
    fs::create_dir(&out).unwrap();
    let out = out.canonicalize().unwrap();
    let packaged = site.run(&[
        "module",
        "package",
        author.to_str().unwrap(),
        "--output-dir",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert!(packaged.status.success(), "{packaged:?}");
    let report: Value = serde_json::from_slice(&packaged.stdout).unwrap();
    assert_eq!(report.get("module"), Some(&json!(PACKAGED)));
    let digest = report.get("digest").and_then(Value::as_str).unwrap();
    // The operator has only the published directory.
    fs::remove_dir_all(author).unwrap();

    let added = site.run(&[
        "marketplace",
        "add",
        "local",
        "--kind",
        "local",
        "--location",
        out.join("ix-index.json").to_str().unwrap(),
        "--publisher",
        "acme",
    ]);
    assert!(added.status.success(), "{added:?}");
    let install = &["install", PACKAGED];
    let plan = site.unapproved(install, "module_install_plan");
    assert!(plan.contains(digest), "{plan}");
    site.approve(install);
    let authority = site.authority();
    assert_eq!(
        authority.pointer("/trust/0/artifact/module"),
        Some(&json!(PACKAGED))
    );
    assert_eq!(
        authority.pointer("/trust/0/artifact/digest"),
        Some(&json!(digest))
    );
    let exported = site.run(&["packaged", "export", "exit", "7"]);
    assert_eq!(exported.status.code(), Some(7), "{exported:?}");
    let inspected = site.run(&["packaged", "inspect", "partial"]);
    assert_eq!(inspected.stdout, b"null\n", "{inspected:?}");
}

#[test]
#[trace("FR-133-AC-4", "FR-133-AC-5", "FR-131-AC-3")]
fn an_approved_revocation_by_each_selector_refuses_the_next_command() {
    let site = Site::new();
    let demo_source = site.installable(DEMO, "demo");
    let install = demo_source.each_ref().map(String::as_str);
    let directory = site.module("linked", PARTNER, "linked");
    site.approve(&["link", directory.to_str().unwrap()]);
    let kept = site.authority();
    let demo = &["demo", "export", "exit", "6"];
    let linked = &["linked", "export", "exit", "9"];

    let selectors = [
        ("--publisher", ""),
        ("--artifact", "/artifact/digest"),
        ("--source", "/artifact/source"),
    ];
    // Every linked module has the same source, so that source also selects the partner.
    let separate = if cfg!(feature = "catalog-writer") {
        3
    } else {
        2
    };
    for &(option, member) in selectors.iter().take(separate) {
        site.approve(&install);
        assert_eq!(site.run(demo).status.code(), Some(6), "{option}");
        let before = site.authority();
        let trust = before.get("trust").and_then(Value::as_array).unwrap();
        let [_, decision] = trust.as_slice() else {
            panic!("{trust:?}");
        };
        let value = if member.is_empty() {
            "agent-ix"
        } else {
            decision.pointer(member).and_then(Value::as_str).unwrap()
        };
        let revoke = &["modules", "revoke", option, value];
        let report = site.unapproved(revoke, "module_revocation_plan");
        assert!(report.contains(DEMO), "{report}");
        assert!(!report.contains(PARTNER), "{report}");
        assert_eq!(site.authority(), before, "{option}");

        site.approve(revoke);
        assert_eq!(site.authority(), kept, "{option}");
        assert_eq!(last_kind(&site.refused(demo)), Some("trust_denied"));
        let kept_module = site.run(linked);
        assert_eq!(
            kept_module.status.code(),
            Some(9),
            "{option}: {kept_module:?}"
        );
    }
    if !cfg!(feature = "catalog-writer") {
        site.approve(&install);
        let revoke = &["modules", "revoke", "--source", "local-link"];
        let report = site.unapproved(revoke, "module_revocation_plan");
        assert!(
            report.contains(DEMO) && report.contains(PARTNER),
            "{report}"
        );
        site.approve(revoke);
        assert_eq!(trust_ids(&site.authority()), [0; 0]);
        for command in [demo, linked] {
            assert_eq!(last_kind(&site.refused(command)), Some("trust_denied"));
        }
    }
}

#[test]
#[trace("FR-115-AC-1", "FR-115-AC-4")]
fn an_approved_rollback_activates_a_retained_receipt_under_its_recorded_trust() {
    let site = Site::new();
    let [action, demo] = &site.installable(DEMO, "demo");
    site.approve(&[action, demo, "--inactive"]);
    let run = &["demo", "export", "exit", "4"];
    assert_eq!(last_kind(&site.refused(run)), Some("command_not_found"));
    let authority = site.authority();
    let listed = site.run(&["modules", "--json"]);
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let receipt: ReceiptId =
        serde_json::from_value(listed.pointer("/0/receipt").unwrap().clone()).unwrap();
    let rollback = &["rollback", &receipt.to_string()];
    let report = site.unapproved(rollback, "module_rollback_plan");
    assert!(report.contains(&receipt.to_string()), "{report}");
    site.approve(rollback);
    assert_eq!(site.run(run).status.code(), Some(4));
    assert_eq!(site.authority(), authority);
}

#[test]
#[trace("FR-133-AC-6", "FR-130-AC-7")]
fn repair_restores_a_lost_authority_lock_and_revocation_works_again() {
    let site = Site::new();
    let demo = site.installable(DEMO, "demo");
    site.approve(&demo.each_ref().map(String::as_str));
    let run = &["demo", "export", "exit", "6"];
    let revoke = &["modules", "revoke", "--publisher", "agent-ix"];
    let lock = site.record().with_extension("lock");
    let valid = fs::read(site.record()).unwrap();

    let lose = || {
        fs::remove_file(&lock).unwrap();
        let refusal = site.refused(run).pop().unwrap();
        assert_eq!(refusal.get("kind"), Some(&json!("state_invalid")));
        let remedy = refusal.get("remedy").and_then(Value::as_str);
        assert!(
            remedy.is_some_and(|text| text.contains("ix modules repair")),
            "{refusal}"
        );
        for command in [&["modules", "authority"][..], revoke] {
            let records = site.refused(command);
            let [refusal] = records.as_slice() else {
                panic!("{records:?}");
            };
            assert_eq!(refusal.get("kind"), Some(&json!("state_invalid")));
            assert_eq!(
                refusal.get("reason"),
                Some(&json!("authority_lock_missing"))
            );
            let remedy = refusal.get("remedy").and_then(Value::as_str).unwrap();
            assert!(remedy.contains("ix modules repair"), "{remedy}");
        }
    };
    let repair = || {
        let output = site.run(&["--diagnostics-format", "json", "modules", "repair"]);
        let kinds: Vec<_> = String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .map(|record| {
                record
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_owned()
            })
            .collect();
        (output.status.success(), kinds)
    };

    lose();
    assert_eq!(
        repair(),
        (true, vec!["module_authority_repaired".to_owned()])
    );
    assert_eq!(repair(), (true, Vec::new()));
    assert_eq!(fs::read(site.record()).unwrap(), valid);
    assert_eq!(site.run(run).status.code(), Some(6));

    // A scope that cannot be recovered does not hold back the authority lock.
    let scopes = site.state().join("module-lifecycle/v1/scopes");
    let scope = fs::read_dir(scopes).unwrap().next().unwrap().unwrap();
    let pointer = scope.path().join("current.json");
    let current = fs::read(&pointer).unwrap();
    lose();
    fs::write(&pointer, b"{}").unwrap();
    let kinds = ["module_authority_repaired", "state_invalid"].map(str::to_owned);
    assert_eq!(repair(), (false, kinds.to_vec()));
    assert!(lock.exists());
    fs::write(&pointer, current).unwrap();

    site.approve(revoke);
    assert_eq!(last_kind(&site.refused(run)), Some("trust_denied"));
}

#[test]
#[trace("FR-130-AC-9", "FR-133-AC-1", "FR-133-AC-6")]
fn a_removed_damaged_record_is_replaced_by_a_new_approval() {
    let site = Site::new();
    let demo = site.installable(DEMO, "demo");
    let install = &demo.each_ref().map(String::as_str);
    let run = &["demo", "export", "exit", "6"];
    site.approve(install);
    fs::write(site.record(), b"{}").unwrap();
    for command in ["authority", "repair"] {
        let records = site.refused(&["modules", command]);
        assert_eq!(last_kind(&records), Some("state_invalid"), "{command}");
    }
    assert_eq!(last_kind(&site.refused(run)), Some("state_invalid"));

    fs::remove_file(site.record()).unwrap();
    assert_eq!(last_kind(&site.refused(run)), Some("trust_denied"));
    site.approve(install);
    assert_eq!(trust_ids(&site.authority()), [2]);
    assert_eq!(site.run(run).status.code(), Some(6));
}
