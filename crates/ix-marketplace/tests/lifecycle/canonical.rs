// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Installation through the canonical module contract (FR-061).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, CanonicalAdmission, Installer, LifecycleCause, LifecycleCode,
    Uninterrupted,
};
use ix_marketplace::{ResolutionLock, TargetPlatform};
use ix_module::manifest::ManifestErrorCode;
use ix_trace_rs::trace;
use semver::Version;

use super::fixture::{ENTRYPOINT, Fixture, Manifest, Package, STARTED, add, archive_of, files};

const MANIFEST: &str = "ix-module.toml";
const TOOL: &str = r#"
manifest_version = 1
id = "fixture/tool"
version = "1.0.0"

[compatibility]
host = "^1.0"
protocols = [1]
platforms = ["linux/x86_64"]

[[commands]]
root = "tool"

[[commands.routes]]
path = []
help = "Run the tool"
executable = { entrypoint = "bin/run", mode = "structured" }
"#;

fn admission(reserved_storage: &[&str]) -> CanonicalAdmission {
    CanonicalAdmission::new(
        Version::new(1, 2, 0),
        TargetPlatform::try_new("linux/x86_64").unwrap(),
        reserved_storage
            .iter()
            .map(|item| (*item).to_owned())
            .collect(),
    )
}

fn installer<'a>(
    fixture: &'a Fixture,
    admission: &'a CanonicalAdmission,
) -> Installer<'a, CanonicalAdmission> {
    Installer::new(
        fixture.catalog.scope.clone(),
        &fixture.catalog,
        &fixture.trust,
        Some(admission),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap()
}

/// Publishes a package whose release declares only the `tool` command.
fn publish(fixture: &Fixture, file: &str, manifest: &str) -> Package {
    fixture
        .publish("tool", "1.0.0", Manifest::command("tool"))
        .with_archive(&archive_of(file, manifest.as_bytes(), false))
}

/// No module content was published and no packaged program ran.
fn assert_inert(root: &Path) {
    let content = root.join("module-lifecycle/v1/content");
    for path in files(root).keys() {
        assert!(!path.starts_with(&content), "{}", path.display());
        assert!(!path.ends_with(STARTED), "{}", path.display());
    }
}

#[test]
#[trace("FR-061-AC-5", "FR-117-AC-1")]
fn every_contract_violation_refuses_the_install_without_running_the_module() {
    use ManifestErrorCode as Code;

    let edited = |from: &str, to: &str| {
        assert!(TOOL.contains(from), "{from}");
        TOOL.replace(from, to)
    };
    let route = TOOL.split_once("[[commands.routes]]").unwrap().1;
    for (manifest, expected) in [
        (
            edited("fixture/tool", "fixture/other"),
            LifecycleCause::Manifest(Code::IdentityMismatch),
        ),
        (
            edited("^1.0", "^2.0"),
            LifecycleCause::Manifest(Code::IncompatibleHost),
        ),
        (
            edited("linux/x86_64", "linux/aarch64"),
            LifecycleCause::Manifest(Code::IncompatiblePlatform),
        ),
        (
            edited("protocols = [1]", "protocols = [2]"),
            LifecycleCause::Manifest(Code::IncompatibleProtocol),
        ),
        (
            edited("manifest_version = 1", "manifest_version = 2"),
            LifecycleCause::Manifest(Code::UnsupportedManifest),
        ),
        (
            edited("help =", "unknown = 1\nhelp ="),
            LifecycleCause::Manifest(Code::InvalidDocument),
        ),
        (
            edited("bin/run", "../run"),
            LifecycleCause::Manifest(Code::UnsafePath),
        ),
        (
            edited("help =", "requires_config = [\"absent\"]\nhelp ="),
            LifecycleCause::Manifest(Code::UnknownReference),
        ),
        (
            format!("{TOOL}\n[[commands.routes]]{route}"),
            LifecycleCause::Manifest(Code::ConflictingDeclaration),
        ),
        (
            edited("root = \"tool\"", "root = \"modules\""),
            LifecycleCause::Manifest(Code::ReservedRoute),
        ),
        (
            edited("version = \"1.0.0\"", "version = \"1.0.1\""),
            LifecycleCause::VersionMismatch,
        ),
        (
            edited("root = \"tool\"", "root = \"other\""),
            LifecycleCause::LockMismatch,
        ),
    ] {
        let mut fixture = Fixture::new();
        fixture.reservations.insert("modules".to_owned());
        let package = publish(&fixture, MANIFEST, &manifest);
        let admission = admission(&[]);
        let installer = installer(&fixture, &admission);
        let error = add(&installer, fixture.lock(&[&package]), true, &Uninterrupted).unwrap_err();
        assert_eq!(
            error.code(),
            LifecycleCode::AdmissionRejected,
            "{expected:?}"
        );
        assert_eq!(error.cause(), Some(expected));
        assert!(installer.list().unwrap().is_empty());
        assert_inert(&fixture.root);
    }
}

#[test]
#[trace("FR-061-AC-5")]
fn an_absent_manifest_and_a_reserved_namespace_are_refused() {
    for (file, reserved, expected) in [
        ("manifest.toml", &[][..], ManifestErrorCode::MissingManifest),
        (
            MANIFEST,
            &["mod-7-fixture-tool"],
            ManifestErrorCode::StorageOwned,
        ),
    ] {
        let fixture = Fixture::new();
        let package = publish(&fixture, file, TOOL);
        let admission = admission(reserved);
        let installer = installer(&fixture, &admission);
        let error = add(&installer, fixture.lock(&[&package]), true, &Uninterrupted).unwrap_err();
        assert_eq!(error.code(), LifecycleCode::AdmissionRejected);
        assert_eq!(error.cause(), Some(LifecycleCause::Manifest(expected)));
        assert_inert(&fixture.root);
    }
}

#[test]
#[trace("FR-061-AC-5", "FR-117-AC-1")]
fn an_admitted_module_keeps_its_typed_manifest_and_does_not_run() {
    let fixture = Fixture::new();
    let package = publish(&fixture, MANIFEST, TOOL);
    let admission = admission(&[]);
    let installer = installer(&fixture, &admission);
    let published = add(&installer, fixture.lock(&[&package]), true, &Uninterrupted).unwrap();
    let manifest = installer
        .manifest(*published.receipts.first().unwrap())
        .unwrap();
    assert_eq!(manifest.id.to_string(), "fixture/tool");
    assert_eq!(manifest.version, Version::new(1, 0, 0));
    assert!(
        !files(&fixture.root)
            .keys()
            .any(|path| path.ends_with(STARTED))
    );
}

#[test]
#[trace("FR-202-AC-3", "FR-202-AC-4")]
fn a_community_source_cannot_claim_a_reserved_route_even_with_the_assigned_identity() {
    let fixture = Fixture::new();
    let package = publish(&fixture, MANIFEST, TOOL);
    let lock = fixture.lock(&[&package]);
    let node = lock.artifacts().first().expect("tool");
    let routes = [(vec!["tool".to_owned()], node.identity().module.clone())].into();
    let adapter = admission(&[]).with_reserved_routes(routes);
    let installer = installer(&fixture, &adapter);
    let error = add(&installer, lock, true, &Uninterrupted).unwrap_err();
    assert_eq!(
        error.cause(),
        Some(LifecycleCause::Manifest(ManifestErrorCode::ReservedRoute))
    );
    assert!(installer.list().unwrap().is_empty());
    assert_inert(&fixture.root);
}

#[test]
#[trace("FR-118-AC-3")]
fn a_link_takes_external_members_only_from_the_supplied_lock() {
    let fixture = Fixture::new();
    let tool = publish(&fixture, MANIFEST, TOOL);
    let directory = fixture.link_dir("one");
    let manifest = format!(
        "{}\n{}",
        TOOL.replace("fixture/tool", "fixture/linked")
            .replace("root = \"tool\"", "root = \"linked\""),
        r#"
[[bundles]]
name = "all"
members = [
  { module = "fixture/linked", kind = "command", name = "linked" },
  { module = "fixture/tool", kind = "command", name = "tool" },
]
"#
    );
    fs::write(directory.join(MANIFEST), manifest).unwrap();
    let admission = admission(&[]);
    let installer = installer(&fixture, &admission);
    let scope = &fixture.catalog.scope;
    let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
    assert_eq!(
        admission.link_lock(scope, &link, None).unwrap_err().code(),
        LifecycleCode::ResolutionConflict
    );
    let dependencies: ResolutionLock = fixture.lock(&[&tool]);
    let lock = admission
        .link_lock(scope, &link, Some(&dependencies))
        .unwrap();
    let selected: BTreeSet<_> = lock
        .artifacts()
        .iter()
        .map(|node| node.identity().module.to_string())
        .collect();
    assert_eq!(
        selected,
        ["fixture/linked", "fixture/tool"].map(str::to_owned).into()
    );
    let plan = installer.plan(lock, true, Some(&link)).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    installer
        .install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    assert_eq!(installer.list().unwrap().len(), 2);
    assert!(!directory.join(ENTRYPOINT).with_file_name(STARTED).exists());
}

#[test]
#[trace("FR-117-AC-3")]
fn a_valid_module_is_not_published_without_an_admission_adapter() {
    let fixture = Fixture::new();
    let package = publish(&fixture, MANIFEST, TOOL);
    let installer = Installer::<CanonicalAdmission>::new(
        fixture.catalog.scope.clone(),
        &fixture.catalog,
        &fixture.trust,
        None,
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    assert_eq!(
        add(&installer, fixture.lock(&[&package]), true, &Uninterrupted)
            .unwrap_err()
            .code(),
        LifecycleCode::AdmissionUnavailable
    );
    assert!(installer.list().unwrap().is_empty());
    assert_inert(&fixture.root);
}
