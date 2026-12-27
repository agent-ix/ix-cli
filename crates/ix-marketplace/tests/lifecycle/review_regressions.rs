// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Receipt authorization, storage retry and release validation regression cases.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactOrigin, ArtifactProvider, ArtifactRequest, AuthorityStore, CommitPhase,
    ContributionBinding, FailurePoint, Installer, LifecycleCause, LifecycleCode, LifecycleControl,
    LifecycleError, LocalArtifacts, Publication, ReceiptAction, Revocation, Uninterrupted,
};
use ix_marketplace::{
    ArtifactIdentity, CatalogErrorCode, CatalogIndex, CatalogRelease, CatalogSource, InstallScope,
    ResolutionLock,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::canonical;
#[cfg(feature = "catalog-writer-draft")]
use super::fixture::add;
use super::fixture::{
    Fault, Fixture, FixtureAdmission, Manifest, Package, in_child, receipt_action, run_child,
};

#[path = "review_dependency_fixture.rs"]
pub(super) mod dependency;

fn install_link(
    fixture: &Fixture,
    installer: &Installer<'_, FixtureAdmission>,
    directory: &Path,
    manifest: Manifest,
    release: (&str, &str),
    activate: bool,
    control: &dyn LifecycleControl,
) -> Result<Publication, LifecycleError> {
    let candidate = installer.capture_link(directory, &Uninterrupted)?;
    let package = Package::linked_release(candidate.digest(), release.0, release.1, manifest);
    let plan = installer.plan(fixture.lock(&[&package]), activate, Some(&candidate))?;
    installer.install(
        &plan,
        &plan.authorize(|_| true)?,
        Some(candidate),
        ArtifactAccess::Offline,
        control,
    )
}

#[test]
#[trace("FR-064-AC-7")]
fn restored_dependency_trust_requires_explicit_reactivation() {
    let fixture = Fixture::new();
    let adapter = canonical::admission(&[]);
    let authority = AuthorityStore::new(&fixture.catalog.scope);
    let tool = dependency::directory(&fixture, "tool", "tool", "1.0.0");
    let profile = dependency::directory(&fixture, "profile", "profile", "1.0.0");
    let member = dependency::install(&fixture, &adapter, &authority, &tool, true).receipts[0];
    let original = dependency::install(&fixture, &adapter, &authority, &profile, true);
    dependency::pin_dependencies(&fixture, &[(original.receipts[0], member)]);
    let installer = dependency::installer(&fixture, &adapter, &authority);
    let dependant = installer
        .bindings()
        .unwrap()
        .into_iter()
        .find(|binding| binding.module.name() == "profile")
        .unwrap();

    let row = installer
        .list()
        .unwrap()
        .into_iter()
        .find(|row| row.receipt == member)
        .unwrap();
    let origin = ArtifactOrigin::Link {
        directory: tool.canonicalize().unwrap(),
    };
    let request = ArtifactRequest {
        scope: &fixture.catalog.scope,
        identity: &row.artifact,
        origin: &origin,
    };
    authority
        .revoke(&Revocation::Artifact(row.artifact.digest.clone()))
        .unwrap();
    assert_eq!(
        installer.authorize(&dependant).err().unwrap().code(),
        LifecycleCode::TrustDenied
    );
    authority.trust(&[request]).unwrap();
    let fresh = dependency::installer(&fixture, &adapter, &authority);
    assert_eq!(fresh.bindings().unwrap(), [] as [ContributionBinding; 0]);
    assert_eq!(
        fresh.authorize(&dependant).err().unwrap().code(),
        LifecycleCode::TrustDenied
    );
    assert_eq!(
        receipt_action(&fresh, ReceiptAction::Rollback, &[dependant.receipt])
            .unwrap_err()
            .code(),
        LifecycleCode::TrustDenied
    );
    assert_eq!(
        fresh.scope_plan().unwrap().generation(),
        original.generation
    );

    receipt_action(
        &fresh,
        ReceiptAction::Rollback,
        &[member, dependant.receipt],
    )
    .unwrap();
    let bindings = fresh.bindings().unwrap();
    assert_eq!(bindings.len(), 2);
    assert!(
        bindings
            .iter()
            .all(|binding| binding.activation != dependant.activation)
    );
    let replaced = bindings
        .iter()
        .find(|binding| binding.receipt == dependant.receipt)
        .unwrap();
    assert!(fresh.authorize(replaced).is_ok());
    assert_eq!(
        fresh.authorize(&dependant).err().unwrap().code(),
        LifecycleCode::ActivationStale
    );
}

#[test]
#[trace("FR-063-AC-5", "FR-063-AC-10")]
fn visible_directories_and_renames_are_synced_on_retry() {
    for point in [
        FailurePoint::DirectorySync,
        FailurePoint::GenesisReferenceSync,
        FailurePoint::EnrollmentSync,
        FailurePoint::ContentSync,
    ] {
        let fixture = Fixture::new();
        let directory = fixture.link_dir("one");
        let install = |activate, control: &dyn LifecycleControl| {
            install_link(
                &fixture,
                &fixture.installer(),
                &directory,
                Manifest::command("linked"),
                ("linked", "1.0.0"),
                activate,
                control,
            )
        };
        let state = fixture.root.join("module-lifecycle/v1");
        // The second attempt starts with the directory or renamed record already visible.
        for _ in 0..2 {
            let reopened = fixture.installer();
            let error = install(true, &Fault(point)).unwrap_err();
            assert_eq!(error.code(), LifecycleCode::StorageUnavailable);
            assert!(reopened.list().unwrap().is_empty());
            let scope = fixture.scope_directory();
            assert!(scope.join("generations").is_dir());
            assert_eq!(
                scope.join("current.json").is_file(),
                point != FailurePoint::DirectorySync
            );
            assert_eq!(
                fs::read_dir(state.join("enrolled")).unwrap().count(),
                usize::from(matches!(
                    point,
                    FailurePoint::EnrollmentSync | FailurePoint::ContentSync
                )),
            );
            assert_eq!(
                fs::read_dir(state.join("content")).unwrap().count(),
                usize::from(point == FailurePoint::ContentSync),
            );
        }
        let result = install(false, &Uninterrupted).unwrap();
        assert_eq!(result.phase, CommitPhase::Installed);
        assert_eq!(fixture.installer().list().unwrap().len(), 1);

        // The store and a retained object are confirmed again before another receipt.
        for point in [FailurePoint::DirectorySync, FailurePoint::ContentSync] {
            let reuse = install(false, &Fault(point));
            assert_eq!(reuse.unwrap_err().code(), LifecycleCode::StorageUnavailable);
        }
        assert_eq!(
            fixture.installer().scope_plan().unwrap().generation(),
            result.generation
        );
    }
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-061-AC-3", "FR-064-AC-2", "FR-119-AC-2")]
fn exact_package_repairs_damaged_retained_content() {
    let damages: [fn(&Path); 3] = [
        |_| {},
        |manifest| fs::write(manifest, "changed manifest").unwrap(),
        |manifest| fs::write(manifest.with_file_name("added.txt"), "added").unwrap(),
    ];
    for damage in damages {
        let fixture = Fixture::new();
        let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
        let installer = fixture.installer();
        let lock = fixture.lock(&[&tool]);
        let first = add(&installer, lock.clone(), true, &Uninterrupted).unwrap();
        let complete = fs::read(&tool.path).unwrap();
        let binding = installer.bindings().unwrap().into_iter().next().unwrap();
        let content = fixture.installed_manifest();
        let manifest = fs::read(&content).unwrap();
        fs::remove_file(&content).unwrap();
        damage(&content);

        let old = installer.list().unwrap();
        assert_eq!(
            old.first().unwrap().ineligible,
            Some(LifecycleCode::ArtifactMismatch)
        );
        assert_eq!(
            installer.bindings().unwrap(),
            [] as [ContributionBinding; 0]
        );
        assert_eq!(
            installer.authorize(&binding).err().unwrap().code(),
            LifecycleCode::ArtifactMismatch
        );
        fs::write(&tool.path, "wrong archive").unwrap();
        assert_eq!(
            add(&installer, lock.clone(), true, &Uninterrupted)
                .unwrap_err()
                .code(),
            LifecycleCode::ArtifactMismatch
        );
        assert_eq!(
            installer.scope_plan().unwrap().generation(),
            first.generation
        );

        fs::write(&tool.path, complete).unwrap();
        let result = add(&installer, lock, true, &Uninterrupted).unwrap();
        assert_eq!(result.generation, first.generation);
        assert_eq!(result.receipts, first.receipts);
        assert_eq!(fs::read(&content).unwrap(), manifest);
        assert!(!content.with_file_name("added.txt").exists());
        assert_eq!(installer.bindings().unwrap().len(), 1);
    }
}

#[test]
#[trace("FR-062-AC-1", "FR-115-AC-2")]
fn receipt_approval_cannot_authorize_another_action() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let published = install_link(
        &fixture,
        &installer,
        &fixture.link_dir("one"),
        Manifest::command("linked"),
        ("linked", "1.0.0"),
        true,
        &Uninterrupted,
    )
    .unwrap();
    let rollback = installer
        .receipt_plan(ReceiptAction::Rollback, &published.receipts)
        .unwrap();
    let remove = installer
        .receipt_plan(ReceiptAction::Uninstall, &published.receipts)
        .unwrap();
    let approval = rollback
        .authorize(|request| {
            request.action() == ReceiptAction::Rollback && request.ids() == published.receipts
        })
        .unwrap();
    assert_eq!(
        installer
            .uninstall(&remove, &approval, &Uninterrupted)
            .unwrap_err()
            .code(),
        LifecycleCode::ApprovalRequired
    );
    assert_eq!(
        installer
            .uninstall(&rollback, &approval, &Uninterrupted)
            .unwrap_err()
            .code(),
        LifecycleCode::ApprovalRequired
    );
    assert_eq!(
        installer.scope_plan().unwrap().generation(),
        published.generation
    );
    assert!(
        installer
            .rollback(&rollback, &approval, &Uninterrupted)
            .is_ok()
    );
}

#[test]
#[trace("FR-062-AC-5")]
fn rollback_applies_whole_selection_guards_in_order() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let tool_manifest = Manifest::command("tool");
    let tool = fixture.link_dir_with("one", &tool_manifest);
    let published = install_link(
        &fixture,
        &installer,
        &tool,
        tool_manifest,
        ("tool", "1.0.0"),
        true,
        &Uninterrupted,
    )
    .unwrap();
    let file = fixture.installed_manifest();
    let absent_manifest = Manifest::command("absent");
    let retired = install_link(
        &fixture,
        &installer,
        &fixture.link_dir_with("absent", &absent_manifest),
        absent_manifest,
        ("absent", "1.0.0"),
        false,
        &Uninterrupted,
    )
    .unwrap();
    let removed = receipt_action(&installer, ReceiptAction::Uninstall, &retired.receipts).unwrap();
    let original = fs::read(&file).unwrap();
    fs::remove_file(&file).unwrap();

    let mut mixed = published.receipts.clone();
    mixed.extend(retired.receipts);
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Rollback, &mixed)
            .unwrap_err()
            .code(),
        LifecycleCode::ReceiptMissing
    );
    let denied = super::fixture::Trust::default();
    denied.revoke(&tool);
    let blocked = fixture
        .catalog
        .installer(&denied, &fixture.admission, &fixture.reservations);
    assert_eq!(
        receipt_action(&blocked, ReceiptAction::Rollback, &published.receipts)
            .unwrap_err()
            .code(),
        LifecycleCode::TrustDenied
    );
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Rollback, &published.receipts)
            .unwrap_err()
            .code(),
        LifecycleCode::ArtifactMismatch
    );
    fs::write(&file, original).unwrap();
    fixture.admission.incompatible();
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Rollback, &published.receipts)
            .unwrap_err()
            .code(),
        LifecycleCode::IncompatibleCandidate
    );
    fixture.admission.change_projection();
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Rollback, &published.receipts)
            .unwrap_err()
            .code(),
        LifecycleCode::AdmissionRejected
    );
    assert_eq!(
        installer.scope_plan().unwrap().generation(),
        removed.generation
    );
}

#[test]
#[trace("FR-062-AC-5", "FR-064-AC-7")]
fn superseded_dependency_trust_precedes_damaged_dependency_content() {
    let fixture = Fixture::new();
    let adapter = canonical::admission(&[]);
    let authority = AuthorityStore::new(&fixture.catalog.scope);
    let tool = dependency::directory(&fixture, "tool", "tool", "1.0.0");
    let profile = dependency::directory(&fixture, "profile", "profile", "1.0.0");
    let member = dependency::install(&fixture, &adapter, &authority, &tool, true).receipts[0];
    let published = dependency::install(&fixture, &adapter, &authority, &profile, true);
    dependency::pin_dependencies(&fixture, &[(published.receipts[0], member)]);
    let installer = dependency::installer(&fixture, &adapter, &authority);
    let bindings = installer.bindings().unwrap();
    let binding = |name: &str| {
        bindings
            .iter()
            .find(|binding| binding.module.name() == name)
            .unwrap()
    };
    let (content, pin) = installer
        .authorize(binding("tool"))
        .unwrap()
        .start(|pin| Ok(pin.content().to_owned()))
        .unwrap();
    drop(pin);
    let row = installer
        .list()
        .unwrap()
        .into_iter()
        .find(|row| row.receipt == member)
        .unwrap();
    authority
        .revoke(&Revocation::Artifact(row.artifact.digest.clone()))
        .unwrap();
    authority
        .trust(&[ArtifactRequest {
            scope: &fixture.catalog.scope,
            identity: &row.artifact,
            origin: &ArtifactOrigin::Link {
                directory: tool.canonicalize().unwrap(),
            },
        }])
        .unwrap();
    fs::remove_file(content.join("ix-module.toml")).unwrap();

    for (selection, code) in [
        (vec![binding("profile").receipt], LifecycleCode::TrustDenied),
        (
            vec![binding("profile").receipt, member],
            LifecycleCode::ArtifactMismatch,
        ),
    ] {
        assert_eq!(
            receipt_action(&installer, ReceiptAction::Rollback, &selection)
                .unwrap_err()
                .code(),
            code
        );
        assert_eq!(
            installer.scope_plan().unwrap().generation(),
            published.generation
        );
    }
}

#[test]
#[trace("FR-062-AC-9")]
fn rollback_requires_the_pinned_receipt_when_the_same_artifact_has_another_active_receipt() {
    let fixture = Fixture::new();
    let adapter = canonical::admission(&[]);
    let authority = AuthorityStore::new(&fixture.catalog.scope);
    let install = |directory, module, version, activate| {
        let directory = dependency::directory(&fixture, directory, module, version);
        dependency::install(&fixture, &adapter, &authority, &directory, activate)
    };
    let required = install("required", "child", "1.0.0", false).receipts[0];
    let pinned = install("pinned", "tool", "1.0.0", false).receipts[0];
    let parent = install("profile", "profile", "1.0.0", false).receipts[0];
    let alternate = install("alternate", "child", "2.0.0", true).receipts[0];
    let active = install("other-tool", "tool", "1.0.0", true);
    dependency::pin_dependencies(
        &fixture,
        &[
            (pinned, required),
            (parent, pinned),
            (active.receipts[0], alternate),
        ],
    );
    let installer = dependency::installer(&fixture, &adapter, &authority);
    let rows = installer.list().unwrap();
    let profile = rows
        .iter()
        .find(|row| row.artifact.module.name() == "profile")
        .unwrap();
    let mut tools = rows
        .iter()
        .filter(|row| row.artifact.module.name() == "tool");
    let (first, second) = (tools.next().unwrap(), tools.next().unwrap());
    assert!(tools.next().is_none());
    assert_eq!(first.artifact, second.artifact);
    assert_ne!(first.receipt, second.receipt);
    assert!(first.activation.is_none());
    assert!(second.activation.is_some());
    let inactive = receipt_action(&installer, ReceiptAction::Rollback, &[profile.receipt]);
    let inactive = inactive.unwrap_err();
    assert_eq!(inactive.code(), LifecycleCode::ActivationRejected);
    assert_eq!(inactive.cause(), Some(LifecycleCause::DependencyInactive));
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Uninstall, &[first.receipt])
            .unwrap_err()
            .code(),
        LifecycleCode::DependencyInUse
    );
    assert_eq!(
        installer.scope_plan().unwrap().generation(),
        active.generation
    );
    receipt_action(
        &installer,
        ReceiptAction::Rollback,
        &[required, pinned, parent],
    )
    .unwrap();
    let current = installer
        .bindings()
        .unwrap()
        .into_iter()
        .find(|binding| binding.module.name() == "tool")
        .unwrap();
    assert_eq!(current.receipt, first.receipt);
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-117-AC-4")]
fn supplied_locks_that_disagree_with_release_edges_publish_nothing() {
    let fixture = Fixture::new();
    let current = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let outdated = fixture.publish("tool", "0.9.0", Manifest::command("tool"));
    let independent = fixture.publish("independent", "1.0.0", Manifest::command("independent"));
    let requirement = |source: &str| {
        json!([{
            "module":"fixture/tool",
            "version":">=1.0.0",
            "source":source,
        }])
    };
    let dependant = fixture.publish_with(
        "dependant",
        "1.0.0",
        Manifest::command("dependant"),
        &requirement("fixture"),
    );
    let elsewhere = fixture.publish_with(
        "elsewhere",
        "1.0.0",
        Manifest::command("elsewhere"),
        &requirement("other"),
    );
    let installer = fixture.installer();
    for (case, lock) in [
        ("omitted dependency", fixture.lock(&[&dependant])),
        (
            "undeclared dependency",
            fixture.lock_with_edges(&[&independent, &current], &["tool"]),
        ),
        (
            "disallowed version",
            fixture.lock_with_edges(&[&dependant, &outdated], &["tool"]),
        ),
        (
            "disallowed source",
            fixture.lock_with_edges(&[&elsewhere, &current], &["tool"]),
        ),
    ] {
        assert_eq!(
            add(&installer, lock, true, &Uninterrupted)
                .unwrap_err()
                .code(),
            LifecycleCode::ResolutionConflict,
            "{case}"
        );
        assert!(installer.list().unwrap().is_empty(), "{case}");
    }
    let valid = fixture.lock_with_edges(&[&dependant, &current], &["tool"]);
    add(&installer, valid, true, &Uninterrupted).unwrap();
    assert_eq!(installer.list().unwrap().len(), 2);
}

/// Records which identities and package bytes the installer requests.
pub(super) struct Recording<'a> {
    pub(super) inner: LocalArtifacts<'a>,
    pub(super) releases: RefCell<Vec<ArtifactIdentity>>,
    pub(super) opens: Cell<usize>,
}

impl ArtifactProvider for Recording<'_> {
    fn registration(&self, request: ArtifactRequest<'_>) -> Option<[u8; 32]> {
        self.inner.registration(request)
    }

    fn release(
        &self,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<CatalogRelease, LifecycleError> {
        self.releases.borrow_mut().push(request.identity.clone());
        self.inner.release(request, access)
    }

    fn open(
        &self,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<Box<dyn Read>, LifecycleError> {
        self.opens.set(self.opens.get() + 1);
        self.inner.open(request, access)
    }
}

/// Checks exact metadata and reads the selected package without publishing a receipt.
fn read_package_from(
    sources: &[CatalogSource],
    lock: &ResolutionLock,
    access: ArtifactAccess,
) -> (Result<Vec<u8>, LifecycleCode>, usize) {
    let provider = Recording {
        inner: LocalArtifacts::new(sources),
        releases: RefCell::default(),
        opens: Cell::new(0),
    };
    let scope = lock.scope();
    let [node] = lock.artifacts() else {
        panic!("fixture expects one locked artifact");
    };
    let request = ArtifactRequest {
        scope: &scope,
        identity: node.identity(),
        origin: &ArtifactOrigin::Catalog,
    };
    let outcome = provider
        .release(request, access)
        .and_then(|_| provider.open(request, access))
        .map(|mut reader| {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).unwrap();
            bytes
        })
        .map_err(|error| error.code());
    assert_eq!(provider.releases.into_inner(), [node.identity().clone()]);
    (outcome, provider.opens.get())
}

#[test]
#[trace("FR-116-AC-3")]
fn missing_exact_release_metadata_is_reported_before_any_package_read() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let lock = fixture.lock(&[&tool]);
    let complete = fs::read(&fixture.catalog.index).unwrap();
    fixture.edit_index(|index| *index.get_mut("entries").unwrap() = json!([]));
    assert!(tool.path.is_file());

    // Another source offers every identity field except the locked source.
    let other = Fixture::new();
    let same = other.publish("tool", "1.0.0", Manifest::command("tool"));
    assert_eq!(fs::read(&same.path).unwrap(), fs::read(&tool.path).unwrap());
    let other_source: CatalogSource = serde_json::from_value(json!({
        "id":"other",
        "publisher":"fixture",
        "location":{"kind":"local","path":other.catalog.index},
    }))
    .unwrap();
    let own = fixture.catalog.source.clone();
    for sources in [vec![own.clone()], vec![own.clone(), other_source]] {
        for access in [ArtifactAccess::Offline, ArtifactAccess::Online] {
            assert_eq!(
                read_package_from(&sources, &lock, access),
                (Err(LifecycleCode::ReleaseMetadataUnavailable), 0),
            );
        }
    }

    fs::write(&fixture.catalog.index, complete).unwrap();
    assert_eq!(
        read_package_from(&[own], &lock, ArtifactAccess::Offline),
        (Ok(fs::read(&tool.path).unwrap()), 1),
    );
}

#[test]
#[trace("FR-116-AC-2", "FR-116-AC-3")]
fn exact_metadata_without_contained_package_bytes_reports_the_missing_artifact() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let lock = fixture.lock(&[&tool]);
    let sources = [fixture.catalog.source.clone()];
    let directory = fixture.catalog.index.parent().unwrap();
    let outside = fixture.root.with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    fs::copy(&tool.path, outside.join("tool.tar")).unwrap();
    std::os::unix::fs::symlink(outside.join("tool.tar"), directory.join("alias.tar")).unwrap();
    std::os::unix::fs::symlink(&outside, directory.join("alias")).unwrap();

    for location in [
        None,
        Some("absent.tar"),
        Some("alias.tar"),
        Some("alias/tool.tar"),
    ] {
        set_location(&fixture, location.map(|value| json!(value)));
        for (access, code) in [
            (
                ArtifactAccess::Offline,
                LifecycleCode::OfflineArtifactMissing,
            ),
            (ArtifactAccess::Online, LifecycleCode::ArtifactUnavailable),
        ] {
            assert_eq!(
                read_package_from(&sources, &lock, access),
                (Err(code), 1),
                "{location:?}"
            );
        }
    }
}

#[test]
#[trace("FR-116-AC-2")]
fn a_symlinked_index_path_resolves_and_reads_the_same_package() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let expected = fixture.lock(&[&tool]);
    let published = fixture.catalog.index.parent().unwrap();
    let directory = fixture.root.with_file_name("linked-directory");
    std::os::unix::fs::symlink(published, &directory).unwrap();
    let file = fixture.root.with_file_name("linked-file");
    fs::create_dir(&file).unwrap();
    fs::copy(&tool.path, file.join(tool.path.file_name().unwrap())).unwrap();
    std::os::unix::fs::symlink(&fixture.catalog.index, file.join("ix-index.json")).unwrap();

    for directory in [directory, file] {
        let fresh = Fixture::new();
        let index = directory.join("ix-index.json");
        let mut catalog = fresh.catalog.clone();
        catalog.source = serde_json::from_value(json!({
            "id":"fixture", "publisher":"fixture", "location":{"kind":"local","path":index},
        }))
        .unwrap();
        let lock = catalog.resolve("tool");
        assert_eq!(lock.artifacts(), expected.artifacts());
        assert_eq!(
            read_package_from(&[catalog.source], &lock, ArtifactAccess::Offline),
            (Ok(fs::read(&tool.path).unwrap()), 1),
            "{}",
            directory.display()
        );
    }
}

/// Replaces or removes the first published artifact's locator.
fn set_location(fixture: &Fixture, location: Option<Value>) {
    fixture.edit_index(|index| {
        let artifact = index
            .pointer_mut("/entries/0/release/artifacts/0")
            .unwrap()
            .as_object_mut()
            .unwrap();
        match location {
            Some(location) => artifact.insert("location".to_owned(), location),
            None => artifact.remove("location"),
        };
    });
}

#[test]
#[trace("FR-116-AC-1")]
fn locators_round_trip_without_entering_the_lock_and_refuse_invalid_paths() {
    let fixture = Fixture::new();
    fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let longest = "a".repeat(1_024);
    let mut locks = BTreeSet::new();
    for location in [
        None,
        Some("tool-1.0.0.tar"),
        Some("nested/v1_0/tool.tar"),
        Some(longest.as_str()),
    ] {
        let expected = location.map(|value| json!(value));
        set_location(&fixture, expected.clone());
        let index = CatalogIndex::decode(&fs::read(&fixture.catalog.index).unwrap()).unwrap();
        let encoded = serde_json::to_value(&index).unwrap();
        assert_eq!(
            encoded.pointer("/entries/0/release/artifacts/0/location"),
            expected.as_ref()
        );
        assert_eq!(
            CatalogIndex::decode(encoded.to_string().as_bytes()).unwrap(),
            index
        );
        locks.insert(serde_json::to_string(&fixture.catalog.resolve("tool")).unwrap());
    }
    assert_eq!(locks.len(), 1);

    for invalid in [
        json!(null),
        json!(""),
        json!("/tool.tar"),
        json!("../tool.tar"),
        json!("nested/../tool.tar"),
        json!("./tool.tar"),
        json!("nested//tool.tar"),
        json!("nested/"),
        json!("nested%2Ftool.tar"),
        json!("nested\\tool.tar"),
        json!("https://example.test/tool.tar"),
        json!(format!("{longest}a")),
        json!(1),
    ] {
        set_location(&fixture, Some(invalid.clone()));
        assert_eq!(
            CatalogIndex::decode(&fs::read(&fixture.catalog.index).unwrap())
                .unwrap_err()
                .code(),
            CatalogErrorCode::IndexInvalid,
            "{invalid}"
        );
    }
}

fn stages(root: &Path) -> BTreeSet<PathBuf> {
    fs::read_dir(root.join("module-lifecycle/v1/staging"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

/// Runs reclamation in another process while an install holds its sealed stage.
struct ReclaimWhenStaged<'a> {
    root: &'a Path,
    live: Cell<usize>,
}

impl LifecycleControl for ReclaimWhenStaged<'_> {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == FailurePoint::Staged {
            let before = stages(self.root);
            run_child("review_regressions::reclaim_child", self.root);
            assert_eq!(stages(self.root), before);
            self.live.set(before.len());
        }
        Ok(())
    }
}

#[test]
#[trace("FR-063-AC-7")]
fn second_process_reclaims_only_abandoned_stages() {
    let fixture = Fixture::new();
    let installer = fixture.installer();

    fixture.link_dir("abandoned");
    run_child("review_regressions::abandon_stage_child", &fixture.root);
    let abandoned = stages(&fixture.root);
    assert_eq!(abandoned.len(), 1);
    let link = installer
        .capture_link(&fixture.link_dir("one"), &Uninterrupted)
        .unwrap();
    assert_eq!(stages(&fixture.root).len(), 2);
    run_child("review_regressions::reclaim_child", &fixture.root);
    let live = stages(&fixture.root);
    assert_eq!(live.len(), 1);
    assert!(live.is_disjoint(&abandoned));

    let control = ReclaimWhenStaged {
        root: &fixture.root,
        live: Cell::new(0),
    };
    let tool = Manifest::command("tool");
    let published = install_link(
        &fixture,
        &installer,
        &fixture.link_dir_with("install", &tool),
        tool,
        ("tool", "1.0.0"),
        true,
        &control,
    )
    .unwrap();
    assert_eq!(published.phase, CommitPhase::Active);
    assert_eq!(control.live.get(), 2);

    let plan = installer
        .plan(
            fixture.lock(&[&Package::linked(link.digest())]),
            true,
            Some(&link),
        )
        .unwrap();
    let approval = plan
        .authorize(|_| {
            run_child("review_regressions::reclaim_child", &fixture.root);
            stages(&fixture.root) == live
        })
        .unwrap();
    let linked = installer
        .install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    assert_eq!(linked.phase, CommitPhase::Active);
    assert_eq!(installer.bindings().unwrap().len(), 2);
    assert!(stages(&fixture.root).is_empty());
}

#[test]
fn reclaim_child() {
    in_child(|_, installer| installer.reclaim().unwrap());
}

#[test]
fn abandon_stage_child() {
    in_child(|root, installer| {
        let directory = root.with_file_name("abandoned");
        let candidate = installer.capture_link(&directory, &Uninterrupted).unwrap();
        // Process exit releases ownership without running the stage's cleanup.
        std::mem::forget(candidate);
    });
}

/// Rewrites one locked module's contribution declarations.
#[cfg(feature = "catalog-writer-draft")]
fn redeclare(
    fixture: &Fixture,
    lock: &ResolutionLock,
    changes: &[(&str, Value)],
) -> ResolutionLock {
    let mut value = serde_json::to_value(lock).unwrap();
    for node in value.get_mut("artifacts").unwrap().as_array_mut().unwrap() {
        for (module, contributions) in changes {
            if node.pointer("/artifact/module") == Some(&json!(format!("fixture/{module}"))) {
                node.get_mut("contributions")
                    .unwrap()
                    .clone_from(contributions);
            }
        }
    }
    ResolutionLock::decode(value.to_string().as_bytes(), &fixture.catalog.scope).unwrap()
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-117-AC-2")]
fn verified_artifacts_that_disagree_with_locked_declarations_publish_nothing() {
    let fixture = Fixture::new();
    fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    fixture.publish("profile", "1.0.0", Manifest::profile("tool"));
    let lock = fixture.catalog.resolve("profile");
    let declaration =
        |kind: &str, name: &str| json!({"key":{"kind":kind,"name":name},"members":[]});
    let member = |name: &str| {
        json!([{
            "key":{"kind":"profile","name":"development"},
            "members":[{
                "module":"fixture/tool",
                "kind":"command",
                "name":name,
            }],
        }])
    };
    let installer = fixture.installer();
    for (case, changes) in [
        (
            "artifact adds a command",
            vec![
                ("tool", json!([declaration("command", "other")])),
                ("profile", member("other")),
            ],
        ),
        (
            "artifact lacks a server",
            vec![(
                "tool",
                json!([
                    declaration("command", "tool"),
                    declaration("server", "tool")
                ]),
            )],
        ),
        (
            "artifact changes an external member",
            vec![
                (
                    "tool",
                    json!([
                        declaration("command", "tool"),
                        declaration("command", "other")
                    ]),
                ),
                ("profile", member("other")),
            ],
        ),
    ] {
        let changed = redeclare(&fixture, &lock, &changes);
        let refusal = add(&installer, changed, true, &Uninterrupted).unwrap_err();
        assert_eq!(refusal.code(), LifecycleCode::AdmissionRejected, "{case}");
        assert_eq!(
            refusal.cause(),
            Some(LifecycleCause::LockMismatch),
            "{case}"
        );
        assert!(installer.list().unwrap().is_empty(), "{case}");
    }
    add(&installer, lock, true, &Uninterrupted).unwrap();
    assert_eq!(installer.list().unwrap().len(), 2);
}

#[test]
#[trace("FR-115-AC-3", "FR-115-AC-4")]
fn inactive_installs_and_exact_receipt_selection_preserve_the_active_version() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let tool = Manifest::command("tool");
    let first = fixture.link_dir_with("first", &tool);
    let second = fixture.link_dir_with("second", &tool);
    fs::write(second.join("payload.txt"), "version 2").unwrap();
    let install = |directory, version, activate, control: &dyn LifecycleControl| {
        install_link(
            &fixture,
            &installer,
            directory,
            Manifest::command("tool"),
            ("tool", version),
            activate,
            control,
        )
    };
    let selected = install(&first, "1.0.0", true, &Uninterrupted).unwrap();
    assert_eq!(selected.phase, CommitPhase::Active);
    let bindings = installer.bindings().unwrap();

    let interrupted = install(&second, "2.0.0", true, &Fault(FailurePoint::Installed)).unwrap_err();
    let retained = interrupted.committed().unwrap().clone();
    assert_eq!(retained.phase, CommitPhase::Installed);
    let repeated = install(&second, "2.0.0", false, &Uninterrupted).unwrap();
    assert_eq!(repeated.phase, CommitPhase::Unchanged);
    assert_eq!(repeated.receipts, retained.receipts);
    assert_eq!(installer.bindings().unwrap(), bindings);

    let project = fixture.root.with_file_name("project");
    fs::create_dir(&project).unwrap();
    let project = InstallScope::project(&fixture.root, &project).unwrap();
    let other = fixture.catalog.for_scope(project);
    let other = other.installer(&fixture.trust, &fixture.admission, &fixture.reservations);
    assert_eq!(
        receipt_action(&other, ReceiptAction::Rollback, &selected.receipts)
            .unwrap_err()
            .code(),
        LifecycleCode::ReceiptMissing
    );
    assert!(other.list().unwrap().is_empty());

    let removed = receipt_action(&installer, ReceiptAction::Uninstall, &retained.receipts).unwrap();
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Rollback, &retained.receipts)
            .unwrap_err()
            .code(),
        LifecycleCode::ReceiptMissing
    );
    let absent = receipt_action(&installer, ReceiptAction::Uninstall, &retained.receipts).unwrap();
    assert_eq!(absent.phase, CommitPhase::Unchanged);
    assert_eq!(absent.generation, removed.generation);
    assert_eq!(installer.bindings().unwrap(), bindings);
}
