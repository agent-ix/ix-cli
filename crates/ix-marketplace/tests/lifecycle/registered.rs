// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Registered catalog receipts, and scopes that retain receipts of an earlier release (FR-060).

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, CatalogArtifacts,
    Installer, LifecycleCode, LocalArtifacts, ModuleListing, ReceiptAction, ReceiptId,
    Uninterrupted, switch_guard,
};
use ix_marketplace::{
    CatalogCache, CatalogError, CatalogErrorCode, CatalogFetcher, CatalogSource, PackageFetcher,
    PackageLocation, PackageRelease, ResolutionLock,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::canonical::{TOOL, admission};
use super::fixture::{Catalog, Fixture, Manifest, Package, archive_of, files, receipt_action};

/// Members that `rust-v0.1.0` did not write to a receipt.
const EVIDENCE: [&str; 4] = ["party", "review", "registration", "assignments"];

fn publish(fixture: &Fixture, name: &str) -> Package {
    publish_needing(fixture, name, &json!([]))
}

fn publish_needing(fixture: &Fixture, name: &str, dependencies: &Value) -> Package {
    let manifest = TOOL
        .replace("fixture/tool", &format!("fixture/{name}"))
        .replace("root = \"tool\"", &format!("root = \"{name}\""));
    fixture
        .publish_with(name, "1.0.0", Manifest::command(name), dependencies)
        .with_archive(&archive_of("ix-module.toml", manifest.as_bytes(), false))
}

struct Host<'a> {
    fixture: &'a Fixture,
    catalog: &'a Catalog,
    authority: AuthorityStore,
    admission: CanonicalAdmission,
}

impl<'a> Host<'a> {
    fn new(fixture: &'a Fixture, catalog: &'a Catalog) -> Self {
        Self {
            fixture,
            catalog,
            authority: AuthorityStore::new(&catalog.scope),
            admission: admission(&[]),
        }
    }

    fn installer(&self) -> Installer<'_, CanonicalAdmission> {
        Installer::new(
            self.catalog.scope.clone(),
            self.catalog,
            &self.authority,
            Some(&self.admission),
            &self.fixture.reservations,
            ArtifactLimits::default(),
        )
        .unwrap()
    }

    /// Approve, trust and activate a catalog release.
    fn install(&self, package: &Package) -> Result<ReceiptId, LifecycleCode> {
        let installer = self.installer();
        let plan = installer
            .plan(self.catalog.lock(&[package]), true, None)
            .map_err(|error| error.code())?;
        let approval = plan.authorize(|_| true).unwrap();
        self.authority
            .trust_install(&plan, &approval)
            .map_err(|error| error.code())?;
        installer
            .install(
                &plan,
                &approval,
                None,
                ArtifactAccess::Offline,
                &Uninterrupted,
            )
            .map(|publication| *publication.receipts.first().unwrap())
            .map_err(|error| error.code())
    }

    fn link(&self, name: &str) {
        let installer = self.installer();
        let directory = self.fixture.link_dir(name);
        let manifest = TOOL
            .replace("fixture/tool", &format!("fixture/{name}"))
            .replace("root = \"tool\"", &format!("root = \"{name}\""));
        fs::write(directory.join("ix-module.toml"), manifest).unwrap();
        let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
        let lock = self
            .admission
            .link_lock(&self.catalog.scope, &link, None)
            .unwrap();
        let plan = installer.plan(lock, true, Some(&link)).unwrap();
        let approval = plan.authorize(|_| true).unwrap();
        self.authority.trust_install(&plan, &approval).unwrap();
        installer
            .install(
                &plan,
                &approval,
                Some(link),
                ArtifactAccess::Offline,
                &Uninterrupted,
            )
            .unwrap();
    }

    fn row(&self, id: ReceiptId) -> ModuleListing {
        let rows = self.installer().list().unwrap();
        rows.into_iter().find(|row| row.receipt == id).unwrap()
    }

    /// Whether the active command of `name` starts.
    fn starts(&self, name: &str) -> bool {
        let installer = self.installer();
        let binding = installer
            .bindings()
            .unwrap()
            .into_iter()
            .find(|binding| binding.module.name() == name);
        binding.is_some_and(|binding| {
            installer
                .authorize(&binding)
                .unwrap()
                .start(|_| Ok(()))
                .is_ok()
        })
    }

    fn uninstall(&self, id: ReceiptId) {
        receipt_action(&self.installer(), ReceiptAction::Uninstall, &[id]).unwrap();
    }
}

fn authority_record(root: &Path) -> PathBuf {
    root.join("module-lifecycle/v1/authority.json")
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn generations(fixture: &Fixture) -> Vec<PathBuf> {
    fs::read_dir(fixture.scope_directory().join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn current(fixture: &Fixture) -> Value {
    let scope = fixture.scope_directory();
    let id = read(&scope.join("current.json"))["id"].clone();
    read(&scope.join(format!("generations/{id}.json")))
}

/// The stored receipt, without the generation that holds it.
fn stored(fixture: &Fixture, id: ReceiptId) -> Value {
    let generation = current(fixture);
    let receipts = generation["receipts"].as_array().unwrap();
    let receipt = receipts.iter().find(|receipt| receipt["id"] == json!(id));
    receipt.unwrap().clone()
}

/// Rewrite the state to version 1, which binds no registration to a trust decision.
fn restore_version_one(fixture: &Fixture, original: bool) {
    let path = authority_record(&fixture.root);
    let mut authority = read(&path);
    authority["version"] = json!(1);
    authority.as_object_mut().unwrap().remove("registrations");
    fs::write(path, authority.to_string()).unwrap();
    for path in generations(fixture) {
        let mut generation = read(&path);
        super::history::to_version_one(&mut generation);
        if original {
            for receipt in generation["receipts"].as_array_mut().unwrap() {
                for member in EVIDENCE {
                    receipt.as_object_mut().unwrap().remove(member);
                }
            }
        }
        fs::write(path, generation.to_string()).unwrap();
    }
}

/// Counts every read of a remote source and serves none.
#[derive(Default)]
struct Unreachable(Cell<usize>);

impl CatalogFetcher for Unreachable {
    fn fetch(&self, _source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        self.0.set(self.0.get() + 1);
        Err(CatalogError::new(
            CatalogErrorCode::FetchFailed,
            "The fixture has no network.",
        ))
    }
}

impl PackageFetcher for Unreachable {
    fn fetch_package(
        &self,
        source: &CatalogSource,
        _location: &PackageLocation,
        _limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        self.fetch(source)
    }

    fn fetch_release_asset(
        &self,
        _release: &PackageRelease,
        _name: &PackageLocation,
        _limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        panic!("no fixture package is in a GitHub release")
    }
}

#[test]
#[trace("FR-117-AC-5")]
fn a_supplied_lock_installs_offline_only_with_exact_release_metadata() {
    let fixture = Fixture::new();
    let child = publish(&fixture, "child");
    let needs = json!([{"module": "fixture/child", "version": "=1.0.0"}]);
    let tool = publish_needing(&fixture, "tool", &needs);
    let supplied = fixture
        .lock_with_edges(&[&tool, &child], &["child"])
        .encode()
        .unwrap();
    let scope = &fixture.catalog.scope;
    let remote: CatalogSource = serde_json::from_value(json!({
        "id": "remote", "publisher": "fixture",
        "location": {"kind": "https", "endpoint": "https://catalog.example/ix-index.json"},
    }))
    .unwrap();
    let elsewhere = String::from_utf8(supplied.clone())
        .unwrap()
        .replace(r#""source":"fixture""#, r#""source":"remote""#);
    assert!(elsewhere.contains(r#""source":"remote""#));

    let sources = [fixture.catalog.source.clone(), remote];
    let cache = CatalogCache::new(fixture.root.join("cache"));
    let network = Unreachable::default();
    let artifacts = CatalogArtifacts::new(
        &sources,
        &cache,
        &network,
        ArtifactLimits::default(),
        ArtifactAccess::Offline,
    );
    let authority = AuthorityStore::new(scope);
    let admission = admission(&[]);
    let installer = Installer::new(
        scope.clone(),
        &artifacts,
        &authority,
        Some(&admission),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    let install = |bytes: &[u8]| {
        let lock = ResolutionLock::decode(bytes, scope).unwrap();
        let plan = installer.plan(lock, true, None)?;
        plan.check_provenance()?;
        let approval = plan.authorize(|_| true)?;
        authority.trust_install(&plan, &approval)?;
        installer.install(
            &plan,
            &approval,
            None,
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
    };

    // The packages stay in place, and one of the two exact releases is unlisted.
    let complete = fs::read(&fixture.catalog.index).unwrap();
    fixture.edit_index(|index| {
        let entries = index["entries"].as_array_mut().unwrap();
        entries.retain(|entry| entry["name"] != "child");
        assert_eq!(entries.len(), 1);
    });
    assert!(child.path.is_file() && tool.path.is_file());
    for lock in [&supplied[..], elsewhere.as_bytes()] {
        assert_eq!(
            install(lock).unwrap_err().code(),
            LifecycleCode::ReleaseMetadataUnavailable
        );
        assert!(installer.list().unwrap().is_empty());
    }

    fs::write(&fixture.catalog.index, complete).unwrap();
    assert_eq!(install(&supplied).unwrap().receipts.len(), 2);
    assert_eq!(installer.bindings().unwrap().len(), 2);
    assert_eq!(network.0.get(), 0);
}

#[test]
#[trace("FR-060-AC-7", "FR-130-AC-1", "FR-214-AC-4")]
fn an_approved_catalog_release_binds_its_registration_in_trust_and_receipt() {
    for scoped in [false, true] {
        let fixture = Fixture::new();
        let catalog = if scoped {
            fixture.project("project")
        } else {
            fixture.catalog.clone()
        };
        let package = publish(&fixture, "tool");
        let review = json!({"reviewer": "Reviewer A", "date": "2026-11-18"});
        fixture.edit_index(|index| index["entries"][0]["review"] = review.clone());
        let host = Host::new(&fixture, &catalog);

        // Neither a decision nor a plan without the registration changes the state.
        let before = files(&fixture.root);
        let installer = host.installer();
        let plan = installer
            .plan(catalog.lock(&[&package]), true, None)
            .unwrap();
        let requests: Vec<_> = plan.requests().collect();
        assert_eq!(
            host.authority.trust(&requests).unwrap_err().code(),
            LifecycleCode::ApprovalRequired
        );
        let unregistered = LocalArtifacts::new(&[]);
        let installer = Installer::new(
            catalog.scope.clone(),
            &unregistered,
            &host.authority,
            Some(&host.admission),
            &fixture.reservations,
            ArtifactLimits::default(),
        )
        .unwrap();
        let refused = installer
            .plan(catalog.lock(&[&package]), true, None)
            .and_then(|plan| plan.check_provenance());
        assert_eq!(
            refused.unwrap_err().code(),
            LifecycleCode::ReleaseMetadataUnavailable
        );
        assert_eq!(files(&fixture.root), before);

        let id = host.install(&package).unwrap();
        assert!(host.starts("tool"));
        assert_eq!(host.row(id).ineligible, None);
        let generation = current(&fixture);
        let receipt = stored(&fixture, id);
        let authority = read(&authority_record(&fixture.root));
        assert_eq!(generation["version"], json!(2));
        assert_eq!(authority["version"], json!(2));
        let decision = &authority["registrations"][receipt["verification"].to_string()];
        for member in EVIDENCE {
            assert_eq!(receipt[member], decision[member], "{member}");
        }
        assert_eq!(receipt["review"], review);
        assert_eq!(receipt["registration"].as_array().unwrap().len(), 32);
        switch_guard(&fixture.root).unwrap().confirm().unwrap();

        host.uninstall(id);
        assert_eq!(current(&fixture)["version"], json!(2));
        host.link("linked");
        assert_eq!(current(&fixture)["version"], json!(2));
        assert!(host.starts("linked"));
    }
}

#[test]
#[trace("FR-060-AC-5", "FR-060-AC-9", "FR-214-AC-9")]
fn a_scope_with_an_original_catalog_receipt_accepts_every_change() {
    for scoped in [false, true] {
        let fixture = Fixture::new();
        let catalog = if scoped {
            fixture.project("project")
        } else {
            fixture.catalog.clone()
        };
        let tool = publish(&fixture, "tool");
        let other = publish(&fixture, "other");
        let host = Host::new(&fixture, &catalog);
        let original = host.install(&tool).unwrap();
        restore_version_one(&fixture, true);
        let kept = stored(&fixture, original);

        let state = files(&fixture.root);
        let unproven = || {
            assert_eq!(
                host.row(original).ineligible,
                Some(LifecycleCode::TrustDenied)
            );
            assert_eq!(stored(&fixture, original), kept);
        };
        unproven();
        assert!(!host.starts("tool"));
        host.installer().repair(&Uninterrupted).unwrap();
        host.installer().reclaim().unwrap();
        switch_guard(&fixture.root).unwrap().confirm().unwrap();
        assert_eq!(files(&fixture.root), state);

        host.link("linked");
        unproven();
        assert_eq!(current(&fixture)["version"], json!(2));
        let beside = host.install(&other).unwrap();
        unproven();
        assert!(host.starts("linked") && host.starts("other"));
        assert!(!host.starts("tool"));
        host.uninstall(beside);
        unproven();

        let renewed = host.install(&tool).unwrap();
        assert_ne!(renewed, original);
        assert!(host.starts("tool"));
        unproven();
        host.uninstall(original);
        host.installer().reclaim().unwrap();
        assert!(host.starts("tool") && host.starts("linked"));
        switch_guard(&fixture.root).unwrap().confirm().unwrap();
    }
}

#[test]
#[trace("FR-060-AC-5", "FR-060-AC-9")]
fn an_enriched_version_one_receipt_needs_bound_trust_after_the_next_publication() {
    let fixture = Fixture::new();
    let tool = publish(&fixture, "tool");
    let host = Host::new(&fixture, &fixture.catalog);
    let enriched = host.install(&tool).unwrap();
    restore_version_one(&fixture, false);
    let kept = stored(&fixture, enriched);
    assert!(host.starts("tool"));

    host.link("linked");
    assert_eq!(current(&fixture)["version"], json!(2));
    assert!(host.starts("linked") && !host.starts("tool"));
    assert_eq!(
        host.row(enriched).ineligible,
        Some(LifecycleCode::TrustDenied)
    );
    // The same release has the same evidence, so the retained receipt is selected again.
    assert_eq!(host.install(&tool).unwrap(), enriched);
    assert_eq!(stored(&fixture, enriched), kept);
    assert!(host.starts("tool") && host.starts("linked"));
}
