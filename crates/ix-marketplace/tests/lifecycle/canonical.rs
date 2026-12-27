// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Installation through the canonical module contract (FR-061).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, CanonicalAdmission, Installer, LifecycleCause, LifecycleCode,
    LifecycleError, LinkCandidate, Publication, Uninterrupted,
};
use ix_marketplace::{ResolutionLock, TargetPlatform};
use ix_module::manifest::ManifestErrorCode;
use ix_trace_rs::trace;
use semver::Version;

use super::fixture::{ENTRYPOINT, Fixture, Manifest, Package, STARTED, archive_of, files};

#[cfg(feature = "catalog-writer-draft")]
#[path = "canonical_private_catalog.rs"]
mod private_catalog;

const MANIFEST: &str = "ix-module.toml";
#[path = "retained_scopes.rs"]
mod retained_scopes;

pub(super) const TOOL: &str = r#"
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

pub(super) fn admission(reserved_storage: &[&str]) -> CanonicalAdmission {
    CanonicalAdmission::new(
        Version::new(1, 2, 0),
        TargetPlatform::try_new("linux/x86_64").unwrap(),
        reserved_storage
            .iter()
            .map(|item| (*item).to_owned())
            .collect(),
    )
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-200-AC-4", "FR-200-AC-7", "FR-201-AC-3")]
fn command_variables_follow_the_approved_receipt_between_refreshes() {
    private_catalog::command_variables_follow_the_approved_receipt();
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-200-AC-6")]
fn assigning_an_occupied_root_names_and_preserves_the_active_module() {
    private_catalog::an_occupied_root_preserves_the_active_module();
}

pub(super) fn native_link(site: &Fixture) {
    let adapter = admission(&[]);
    let installer = installer(site, &adapter);
    let directory = site.link_dir("one");
    std::fs::write(directory.join(MANIFEST), TOOL).unwrap();
    let candidate = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let lock = adapter
        .link_lock(&site.catalog.scope, &candidate, None)
        .unwrap();
    let plan = installer.plan(lock, true, Some(&candidate)).unwrap();
    installer
        .install(
            &plan,
            &plan.authorize(|_| true).unwrap(),
            Some(candidate),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
}

pub(super) fn installer<'a>(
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

/// Reuses the valid link's declarations while pinning the exact malformed candidate bytes.
fn locked_link(
    site: &Fixture,
    adapter: &CanonicalAdmission,
    installer: &Installer<'_, CanonicalAdmission>,
    file: &str,
    manifest: &str,
) -> (ResolutionLock, LinkCandidate) {
    let baseline = site.link_dir("baseline");
    fs::write(baseline.join(MANIFEST), TOOL).unwrap();
    let valid = installer.capture_link(&baseline, &Uninterrupted).unwrap();
    let scope = &site.catalog.scope;
    let template = adapter.link_lock(scope, &valid, None).unwrap();

    let input = site.link_dir("selected");
    fs::write(input.join(file), manifest).unwrap();
    let candidate = installer.capture_link(&input, &Uninterrupted).unwrap();
    let mut document = serde_json::to_value(template).unwrap();
    document["artifacts"][0]["artifact"]["digest"] = serde_json::json!(candidate.digest());
    let lock = ResolutionLock::decode(&serde_json::to_vec(&document).unwrap(), scope).unwrap();
    (lock, candidate)
}

fn install_link(
    installer: &Installer<'_, CanonicalAdmission>,
    lock: ResolutionLock,
    candidate: LinkCandidate,
) -> Result<Publication, LifecycleError> {
    let plan = installer.plan(lock, true, Some(&candidate))?;
    let approval = plan.authorize(|_| true)?;
    installer.install(
        &plan,
        &approval,
        Some(candidate),
        ArtifactAccess::Offline,
        &Uninterrupted,
    )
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
        let admission = admission(&[]);
        let installer = installer(&fixture, &admission);
        let (lock, link) = locked_link(&fixture, &admission, &installer, MANIFEST, &manifest);
        let error = install_link(&installer, lock, link).unwrap_err();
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
        let admission = admission(reserved);
        let installer = installer(&fixture, &admission);
        let (lock, link) = locked_link(&fixture, &admission, &installer, file, TOOL);
        let error = install_link(&installer, lock, link).unwrap_err();
        assert_eq!(error.code(), LifecycleCode::AdmissionRejected);
        assert_eq!(error.cause(), Some(LifecycleCause::Manifest(expected)));
        assert_inert(&fixture.root);
    }
}

#[test]
#[trace("FR-061-AC-5", "FR-117-AC-1")]
fn an_admitted_module_keeps_its_typed_manifest_and_does_not_run() {
    let fixture = Fixture::new();
    let admission = admission(&[]);
    let installer = installer(&fixture, &admission);
    let (lock, link) = locked_link(&fixture, &admission, &installer, MANIFEST, TOOL);
    let published = install_link(&installer, lock, link).unwrap();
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
    let node = lock.artifacts().first().unwrap();
    let routes = [(vec!["tool".to_owned()], node.identity().module.clone())].into();
    let adapter = admission(&[]).with_reserved_routes(routes);
    let directory = fixture.link_dir("candidate");
    fs::write(directory.join(MANIFEST), TOOL).unwrap();
    let mut linked_identity = node.identity().clone();
    linked_identity.source = ix_marketplace::CatalogSourceId::try_new("local-link").unwrap();
    adapter
        .module(&fixture.reservations, &linked_identity, &directory)
        .unwrap();
    let error = adapter
        .module(&fixture.reservations, node.identity(), &directory)
        .unwrap_err();
    assert_eq!(
        error.cause(),
        Some(LifecycleCause::Manifest(ManifestErrorCode::ReservedRoute))
    );
}

#[test]
#[trace("FR-118-AC-3", "FR-060-AC-7")]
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
    #[cfg(not(feature = "catalog-writer-draft"))]
    {
        assert_eq!(
            install_link(&installer, lock, link).unwrap_err().code(),
            LifecycleCode::RollbackIncompatible
        );
        assert!(installer.list().unwrap().is_empty());
        assert_inert(&fixture.root);
    }
    #[cfg(feature = "catalog-writer-draft")]
    {
        let installed = install_link(&installer, lock, link).unwrap();
        let rows = installer.list().unwrap();
        assert_eq!(rows.len(), selected.len());
        assert!(
            rows.iter().all(|row| {
                row.activation.is_some() && installed.receipts.contains(&row.receipt)
            })
        );
    }
    assert!(!directory.join(ENTRYPOINT).with_file_name(STARTED).exists());
}

#[test]
#[trace("FR-117-AC-3")]
fn a_valid_module_is_not_published_without_an_admission_adapter() {
    let fixture = Fixture::new();
    let adapter = admission(&[]);
    let writer = installer(&fixture, &adapter);
    let (lock, link) = locked_link(&fixture, &adapter, &writer, MANIFEST, TOOL);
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
        install_link(&installer, lock, link).unwrap_err().code(),
        LifecycleCode::AdmissionUnavailable
    );
    assert!(installer.list().unwrap().is_empty());
    assert_inert(&fixture.root);
}
