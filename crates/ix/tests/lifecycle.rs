// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Base host module routes and fail-closed assembly.
#![allow(clippy::unwrap_used)]

use std::process::{Command, Output};

use ix_trace_rs::trace;

fn command(root: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
    command
        .env_remove("IX_CONFIG_ROOT")
        .env("IX_OFFICIAL_CATALOG", "off")
        .arg("--config-root")
        .arg(root);
    command
}

fn ix(root: &std::path::Path, args: &[&str]) -> Output {
    command(root).args(args).output().unwrap()
}

#[test]
#[trace("FR-115-AC-1", "FR-060-AC-7")]
fn base_distribution_reserves_routes_and_reads_without_creating_state() {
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

    let scope = ix(&root, &["--no-project-config", "modules", "--project"]);
    assert!(!scope.status.success());
    assert!(!root.exists());

    let refusal = ix(
        &root,
        &["--diagnostics-format", "json", "install", "fixture/tool"],
    );
    assert!(!refusal.status.success());
    let diagnostic = String::from_utf8(refusal.stderr).unwrap();
    if cfg!(feature = "catalog-writer") {
        assert!(diagnostic.contains("module_missing"), "{diagnostic}");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    } else {
        assert!(diagnostic.contains("rollback_incompatible"), "{diagnostic}");
        assert!(!root.exists());
    }

    let help = ix(&root, &["--help"]);
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    for command in ["modules", "install", "link", "rollback", "uninstall"] {
        assert!(help.contains(command), "{help}");
    }
}

#[test]
#[trace("FR-115-AC-6")]
fn the_help_of_modules_points_to_the_specification_modules_of_quoin() {
    let temporary = tempfile::tempdir().unwrap();
    for args in [&["modules", "--help"][..], &["modules", "-h"]] {
        let help = ix(temporary.path(), args);
        assert!(help.status.success(), "{help:?}");
        let help = String::from_utf8(help.stdout).unwrap();
        assert!(help.contains("`quoin module`"), "{help}");
    }
}

#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../ix-marketplace/tests/lifecycle/fixture.rs"]
mod marketplace_fixture;

#[cfg(unix)]
mod linked {
    use std::collections::BTreeSet;
    use std::fs;

    use ix_marketplace::TargetPlatform;
    use ix_marketplace::lifecycle::{
        ArtifactAccess, ArtifactLimits, CanonicalAdmission, Installer, LifecycleControl,
        LifecycleError, Publication,
    };
    use semver::Version;

    use super::marketplace_fixture::{Catalog, Fixture};

    /// Links releases of `fixture/<name>` whose receipts the host can read.
    pub(super) struct Linked {
        pub(super) fixture: Fixture,
        admission: CanonicalAdmission,
    }

    impl Linked {
        pub(super) fn new() -> Self {
            Self {
                fixture: Fixture::new(),
                admission: CanonicalAdmission::new(
                    Version::new(1, 0, 0),
                    TargetPlatform::try_new("linux/x86_64").unwrap(),
                    BTreeSet::new(),
                ),
            }
        }

        pub(super) fn installer<'a>(
            &'a self,
            catalog: &'a Catalog,
        ) -> Installer<'a, CanonicalAdmission> {
            Installer::new(
                catalog.scope.clone(),
                catalog,
                &self.fixture.trust,
                Some(&self.admission),
                &self.fixture.reservations,
                ArtifactLimits::default(),
            )
            .unwrap()
        }

        pub(super) fn install(
            &self,
            catalog: &Catalog,
            (name, version): (&str, &str),
            activate: bool,
            control: &dyn LifecycleControl,
        ) -> Result<Publication, LifecycleError> {
            let directory = self.fixture.link_dir(&format!("{name}-{version}"));
            fs::write(directory.join("ix-module.toml"), manifest(name, version)).unwrap();
            let installer = self.installer(catalog);
            let link = installer.capture_link(&directory, control)?;
            let lock = self.admission.link_lock(&catalog.scope, &link, None)?;
            let plan = installer.plan(lock, activate, Some(&link))?;
            let approval = plan.authorize(|_| true)?;
            installer.install(
                &plan,
                &approval,
                Some(link),
                ArtifactAccess::Offline,
                control,
            )
        }
    }

    fn manifest(name: &str, version: &str) -> String {
        format!(
            r#"
            manifest_version = 1
            id = "fixture/{name}"
            version = "{version}"
            [compatibility]
            host = "*"
            [[commands]]
            root = "{name}"
            routes = [
              {{ path = [], help = "Run", executable = {{ entrypoint = "bin/run", mode = "passthrough" }} }},
            ]
            "#
        )
    }
}

/// Requires a refused listing that leaves every persisted byte unchanged.
#[cfg(unix)]
fn refused_listing(root: &std::path::Path) -> serde_json::Value {
    use marketplace_fixture::files;

    let before = files(root);
    let listing = ix(root, &["--diagnostics-format", "json", "modules"]);
    assert!(!listing.status.success());
    assert_eq!(listing.stdout, b"");
    assert_eq!(files(root), before);
    serde_json::from_slice(&listing.stderr).unwrap()
}

#[cfg(unix)]
#[test]
#[trace("FR-063-AC-5", "FR-063-AC-8", "FR-119-AC-1", "FR-119-AC-3")]
fn deployed_host_reopens_structured_receipts_and_repairs_pending_state() {
    use ix_marketplace::lifecycle::{FailurePoint, LifecycleCode, Uninterrupted};
    use marketplace_fixture::{Fault, files};
    use serde_json::{Value, json};
    use std::fs;

    for use_predecessor in [true, false] {
        let site = linked::Linked::new();
        let fixture = &site.fixture;
        for command in [&["modules", "--json"][..], &["modules", "repair", "--json"]] {
            assert!(ix(&fixture.root, command).status.success());
            assert!(files(&fixture.root).is_empty());
        }
        let installer = site.installer(&fixture.catalog);
        let previous = site
            .install(&fixture.catalog, ("tool", "1.0.0"), true, &Uninterrupted)
            .unwrap();
        assert_eq!(
            site.install(
                &fixture.catalog,
                ("tool", "2.0.0"),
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

        let mut expected = files(&fixture.root);
        let repaired = ix(&fixture.root, &["modules", "repair", "--json"]);
        assert!(
            repaired.status.success(),
            "{}",
            String::from_utf8_lossy(&repaired.stderr)
        );
        expected.remove(&marker).unwrap();
        assert_eq!(files(&fixture.root), expected);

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
        let damaged = files(&fixture.root);
        for builtin in [&["--help"][..], &["version"], &["completion", "bash"]] {
            assert!(ix(&fixture.root, builtin).status.success(), "{builtin:?}");
        }
        assert_eq!(files(&fixture.root), damaged);
    }
}

#[cfg(unix)]
#[test]
#[trace("FR-115-AC-1")]
fn project_selection_binds_the_canonical_working_directory() {
    use ix_marketplace::lifecycle::Uninterrupted;

    let site = linked::Linked::new();
    let fixture = &site.fixture;
    site.install(&fixture.catalog, ("tool", "1.0.0"), true, &Uninterrupted)
        .unwrap();
    let catalog = fixture.project("project");
    site.install(&catalog, ("helper", "1.0.0"), true, &Uninterrupted)
        .unwrap();
    let directory = catalog.scope.project_root().unwrap();
    let alias = directory.with_file_name("alias");
    std::os::unix::fs::symlink(directory, &alias).unwrap();
    let unrelated = directory.with_file_name("unrelated");
    std::fs::create_dir(&unrelated).unwrap();

    let modules = |directory: &std::path::Path, args: &[&str]| {
        let output = command(&fixture.root)
            .current_dir(directory)
            .args(["modules", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        rows.iter()
            .map(|row| {
                let id = row.pointer("/artifact/module").unwrap().as_str().unwrap();
                id.strip_prefix("fixture/").unwrap().to_owned()
            })
            .collect::<Vec<_>>()
    };
    for directory in [directory, &alias] {
        assert_eq!(modules(directory, &["--project"]), ["helper"]);
        assert_eq!(modules(directory, &[]), ["tool"]);
    }
    assert_eq!(modules(&unrelated, &["--project"]), [] as [String; 0]);
}

#[cfg(unix)]
#[test]
#[trace("FR-115-AC-2", "FR-115-AC-5")]
fn noninteractive_removal_presents_its_effects_and_requires_approval() {
    use ix_marketplace::lifecycle::{ReceiptAction, Uninterrupted};
    use marketplace_fixture::{files, receipt_action};

    let site = linked::Linked::new();
    let fixture = &site.fixture;
    let installer = site.installer(&fixture.catalog);
    let install = |version: &str, activate| {
        let publication = site
            .install(
                &fixture.catalog,
                ("tool", version),
                activate,
                &Uninterrupted,
            )
            .unwrap();
        *publication.receipts.first().unwrap()
    };
    let inactive = install("1.0.0", false);
    let absent = install("3.0.0", false);
    let active = install("2.0.0", true);
    let removed = receipt_action(&installer, ReceiptAction::Uninstall, &[absent]).unwrap();
    let activation = installer.bindings().unwrap().first().unwrap().activation;

    let before = files(&fixture.root);
    let ids = [active, inactive, absent].map(|id| id.to_string());
    let refusal = command(&fixture.root)
        .args(["--diagnostics-format", "json", "uninstall"])
        .args(&ids)
        .output()
        .unwrap();
    assert!(!refusal.status.success());
    assert_eq!(refusal.stdout, b"");
    assert_eq!(files(&fixture.root), before);
    let records: Vec<serde_json::Value> = String::from_utf8(refusal.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 2, "{records:?}");
    let (plan, error) = (records.first().unwrap(), records.last().unwrap());
    assert_eq!(plan.get("kind").unwrap(), "module_removal_plan");
    let report = plan.get("message").unwrap().as_str().unwrap();
    for expected in [
        format!(
            "{} at generation {}",
            fixture.catalog.scope.state_root().display(),
            removed.generation
        ),
        format!(
            "fixture/tool 2.0.0 (receipt {active}) is active and ends activation {activation}."
        ),
        format!("fixture/tool 1.0.0 (receipt {inactive}) is inactive."),
        format!("Receipt {absent} is already absent."),
    ] {
        assert!(report.contains(&expected), "{report}");
    }
    assert_eq!(error.get("kind").unwrap(), "approval_required");
}

#[cfg(unix)]
#[test]
#[trace("FR-119-AC-3")]
fn an_inaccessible_state_root_is_a_storage_failure() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("file");
    std::fs::write(&file, "").unwrap();
    let cycle = temporary.path().join("cycle");
    std::os::unix::fs::symlink(&cycle, &cycle).unwrap();
    for root in [file.join("root"), cycle.join("root")] {
        for args in [&["modules"][..], &["modules", "repair"]] {
            let refusal = command(&root)
                .args(["--diagnostics-format", "json"])
                .args(args)
                .output()
                .unwrap();
            assert!(!refusal.status.success());
            assert_eq!(refusal.stdout, b"");
            let error: serde_json::Value = serde_json::from_slice(&refusal.stderr).unwrap();
            assert_eq!(error.get("kind").unwrap(), "storage_unavailable", "{error}");
        }
    }
}
