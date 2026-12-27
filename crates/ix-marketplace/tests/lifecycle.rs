// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped installer integration through local catalogs and real storage.
#![cfg(unix)]
#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

#[path = "lifecycle/authority.rs"]
mod authority;
#[path = "lifecycle/boundaries.rs"]
mod boundaries;
#[path = "lifecycle/canonical.rs"]
mod canonical;
#[path = "lifecycle/deployments.rs"]
mod deployments;
#[path = "lifecycle/fixture.rs"]
mod fixture;
#[path = "lifecycle/guards.rs"]
mod guards;
#[path = "lifecycle/history.rs"]
mod history;
#[path = "lifecycle/history_checkpoint.rs"]
mod history_checkpoint;
#[path = "lifecycle/interruption.rs"]
mod interruption;
#[path = "lifecycle/invariants.rs"]
mod invariants;
#[path = "lifecycle/recovery_link.rs"]
mod recovery_link;
#[path = "lifecycle/recovery_marker.rs"]
mod recovery_marker;
#[path = "lifecycle/reopened_authority.rs"]
mod reopened_authority;
#[path = "lifecycle/review_regressions.rs"]
mod review_regressions;

use std::cell::Cell;
use std::fs;
use std::io;
use std::sync::Barrier;

use ix_marketplace::lifecycle::{
    ArtifactAccess, CommitPhase, ContributionBinding, FailurePoint, LifecycleCause, LifecycleCode,
    LifecycleControl, ReceiptAction, Uninterrupted,
};
use ix_trace_rs::trace;
use serde_json::json;

use fixture::{Fault, Fixture, Manifest, Package, add, in_child, receipt_action, run_child};
use recovery_link::LinkRelease;

#[test]
#[trace("FR-060-AC-8", "FR-214-AC-11")]
fn receipt_window_compares_exact_retained_contents_and_validates_native_manifests() {
    let fixture = Fixture::new();
    canonical::native_link(&fixture);
    let scope = fixture.scope_directory();
    let current: serde_json::Value =
        serde_json::from_slice(&fs::read(scope.join("current.json")).unwrap()).unwrap();
    let path = scope
        .join("generations")
        .join(format!("{}.json", current.get("id").unwrap()));
    let mut generation: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let guard = ix_marketplace::lifecycle::rollback_guard(&fixture.root).unwrap();
    *generation
        .pointer_mut("/receipts/0/origin/directory")
        .unwrap() = json!(fixture.root.join("another"));
    fs::write(&path, generation.to_string()).unwrap();
    assert_eq!(
        guard.confirm().unwrap_err().code(),
        LifecycleCode::RollbackIncompatible
    );
    drop(guard);
    *generation.pointer_mut("/receipts/0/manifest").unwrap() = json!({"malformed":true});
    fs::write(&path, generation.to_string()).unwrap();
    let before = fixture::files(&fixture.root);
    assert_eq!(
        ix_marketplace::lifecycle::rollback_guard(&fixture.root)
            .unwrap_err()
            .code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(fixture::files(&fixture.root), before);
}

fn receipt_fields(
    snapshot: &mut serde_json::Value,
) -> &mut serde_json::Map<String, serde_json::Value> {
    snapshot
        .pointer_mut("/receipts/0")
        .unwrap()
        .as_object_mut()
        .unwrap()
}

fn linked_receipt(fixture: &Fixture) -> (std::path::PathBuf, serde_json::Value) {
    let installer = fixture.installer();
    let link = installer
        .capture_link(&fixture.link_dir("one"), &Uninterrupted)
        .unwrap();
    let package = Package::linked(link.digest());
    let plan = installer
        .plan(fixture.lock(&[&package]), true, Some(&link))
        .unwrap();
    let result = installer
        .install(
            &plan,
            &plan.authorize(|_| true).unwrap(),
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    let path = fixture
        .scope_directory()
        .join("generations")
        .join(format!("{}.json", result.generation));
    let snapshot = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    (path, snapshot)
}

#[test]
#[trace("FR-060-AC-5", "FR-060-AC-7", "FR-214-AC-11")]
fn receipt_window_reads_link_shapes_without_rewriting_them() {
    let fixture = Fixture::new();
    let (path, mut snapshot) = linked_receipt(&fixture);
    let installer = fixture.installer();
    let before = installer.bindings().unwrap();
    let receipt = receipt_fields(&mut snapshot);
    for extra in ["party", "review", "registration", "assignments"] {
        assert!(receipt.get(extra).is_none());
    }

    receipt_fields(&mut snapshot).insert("registration".to_owned(), json!(null));
    receipt_fields(&mut snapshot).insert("review".to_owned(), json!(null));
    for enriched in [false, true] {
        if enriched {
            receipt_fields(&mut snapshot).insert("party".to_owned(), json!("linked"));
        }
        fs::write(&path, snapshot.to_string()).unwrap();
        let original = fixture::files(&fixture.root);
        assert_eq!(installer.bindings().unwrap(), before);
        assert_eq!(
            installer.reclaim().unwrap_err().code(),
            LifecycleCode::RollbackIncompatible
        );
        assert_eq!(fixture::files(&fixture.root), original);
    }
}

#[test]
#[trace(
    "FR-060-AC-5",
    "FR-060-AC-6",
    "FR-203-AC-3",
    "FR-203-AC-6",
    "FR-203-AC-8"
)]
fn receipt_window_unbound_catalog_cannot_bypass_its_release_decision() {
    use ix_marketplace::lifecycle::{ArtifactOrigin, ArtifactProvider, ArtifactRequest};

    let fixture = Fixture::new();
    let (path, mut snapshot) = linked_receipt(&fixture);
    let installer = fixture.installer();
    let receipt = snapshot.pointer_mut("/receipts/0").unwrap();
    *receipt.get_mut("origin").unwrap() = json!({"kind":"catalog"});
    *receipt.get_mut("verification").unwrap() = json!(1);
    *receipt.pointer_mut("/artifact/source").unwrap() = json!("fixture");
    *receipt
        .pointer_mut("/lock/artifacts/0/artifact/source")
        .unwrap() = json!("fixture");
    *snapshot.pointer_mut("/active/0/trust/0/1").unwrap() = json!(1);
    fs::write(&path, snapshot.to_string()).unwrap();
    let before = fixture::files(&fixture.root);
    let row = installer.list().unwrap().pop().unwrap();
    assert_eq!(row.ineligible, Some(LifecycleCode::TrustDenied));
    assert_eq!(row.assignments, Vec::new());
    assert_eq!(installer.bindings().unwrap(), Vec::new());
    assert_eq!(fixture::files(&fixture.root), before);
    let registration = fixture
        .catalog
        .registration(ArtifactRequest {
            scope: &fixture.catalog.scope,
            identity: &row.artifact,
            origin: &ArtifactOrigin::Catalog,
        })
        .unwrap();
    receipt_fields(&mut snapshot).insert("registration".to_owned(), json!(registration));
    receipt_fields(&mut snapshot).insert("review".to_owned(), json!(null));
    fs::write(&path, snapshot.to_string()).unwrap();
    assert_eq!(installer.bindings().unwrap().len(), 1);
    receipt_fields(&mut snapshot).insert("registration".to_owned(), json!(null));
    fs::write(&path, snapshot.to_string()).unwrap();
    assert_eq!(
        installer.list().unwrap_err().code(),
        LifecycleCode::StateInvalid
    );
}

#[test]
#[trace("FR-060-AC-5", "FR-060-AC-8", "FR-201-AC-3")]
fn receipt_window_private_claim_cannot_grant_extra_process_variables() {
    let fixture = Fixture::new();
    let (path, mut snapshot) = linked_receipt(&fixture);
    let command = fixture.installer().bindings().unwrap().pop().unwrap();
    let receipt = snapshot.pointer_mut("/receipts/0").unwrap();
    *receipt.get_mut("origin").unwrap() = json!({"kind":"catalog"});
    *receipt.pointer_mut("/artifact/source").unwrap() = json!("fixture");
    *receipt
        .pointer_mut("/lock/artifacts/0/artifact/source")
        .unwrap() = json!("fixture");
    let module = format!("{}/linked", ix_marketplace::OFFICIAL_PUBLISHER);
    receipt_fields(&mut snapshot).extend(
        json!({
            "party":"first_party", "review":null,"registration":vec![7; 32],
            "assignments":[{"root":"linked","module":module,"environment":["EXTRA_SECRET"]}]
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    fs::write(
        &path,
        snapshot.to_string().replace("fixture/linked", &module),
    )
    .unwrap();
    let before = fixture::files(&fixture.root);
    let installer = fixture.installer();
    let row = installer.list().unwrap().pop().unwrap();
    assert_eq!(row.party, ix_marketplace::ModuleOrigin::Community);
    assert_eq!(row.ineligible, Some(LifecycleCode::TrustDenied));
    assert_eq!(row.assignments, Vec::new());
    let error = installer
        .select(&row.artifact.module, &command.contribution)
        .unwrap_err();
    assert_eq!(error.code(), LifecycleCode::TrustDenied);
    assert_eq!(fixture::files(&fixture.root), before);
}

fn first_party_catalog_candidate(
    fixture: &Fixture,
) -> (
    std::path::PathBuf,
    serde_json::Value,
    String,
    ix_marketplace::ArtifactIdentity,
) {
    let (path, mut snapshot) = linked_receipt(fixture);
    let module = format!("{}/linked", ix_marketplace::OFFICIAL_PUBLISHER);
    let receipt = snapshot.pointer_mut("/receipts/0").unwrap();
    *receipt.get_mut("origin").unwrap() = json!({"kind":"catalog"});
    *receipt.pointer_mut("/artifact/source").unwrap() = json!("fixture");
    *receipt
        .pointer_mut("/lock/artifacts/0/artifact/source")
        .unwrap() = json!("fixture");
    *receipt.get_mut("verification").unwrap() = json!(1);
    *snapshot.pointer_mut("/active/0/trust/0/1").unwrap() = json!(1);
    let snapshot: serde_json::Value =
        serde_json::from_str(&snapshot.to_string().replace("fixture/linked", &module)).unwrap();
    let identity: ix_marketplace::ArtifactIdentity =
        serde_json::from_value(snapshot.pointer("/receipts/0/artifact").unwrap().clone()).unwrap();
    (path, snapshot, module, identity)
}

#[test]
#[trace("FR-060-AC-5", "FR-201-AC-3", "FR-200-AC-7")]
fn receipt_window_private_approval_binds_the_exact_environment() {
    use ix_marketplace::lifecycle::{
        ArtifactLimits, ArtifactOrigin, ArtifactProvider, ArtifactRequest, CatalogArtifacts,
        Installer,
    };
    use ix_marketplace::{
        CatalogCache, CatalogError, CatalogFetcher, CatalogSource, HttpsEndpoint, Marketplace,
        SearchMode, SearchRequest, SourceLocation,
    };
    #[derive(Clone)]
    struct ApprovedIndex(Vec<u8>);
    impl CatalogFetcher for ApprovedIndex {
        fn fetch(&self, _: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
            Ok(self.0.clone())
        }
    }
    let fixture = Fixture::new();
    let (path, mut snapshot, module, identity) = first_party_catalog_candidate(&fixture);
    let environment = json!({"root":"linked","module":module,"environment":["METER_HOME"]});
    let address = HttpsEndpoint::try_new("https://example.test/catalog.json").unwrap();
    let registration = CatalogSource::new(
        fixture.catalog.source.id().clone(),
        ix_marketplace::PublisherId::try_new(ix_marketplace::OFFICIAL_PUBLISHER).unwrap(),
        SourceLocation::Private {
            endpoint: address.clone(),
            credential: None,
        },
    );
    let cache = CatalogCache::new(fixture.root.join("read-only-index"))
        .with_assignment_policy(vec![address], ["install".to_owned()].into());
    let approved = ApprovedIndex(json!({
        "schema_version":1,"publisher":ix_marketplace::OFFICIAL_PUBLISHER,
        "entries":[{"name":"linked","version":identity.version,"contributions":["command"],
            "release":{"artifacts":[{"platform":identity.platform,"digest":identity.digest,"location":"package.tar"}],
            "dependencies":[],"contributions":snapshot.pointer("/receipts/0/lock/artifacts/0/contributions").unwrap()}}],
        "assignments":[environment]
    }).to_string().into_bytes());
    let sources = [registration.clone()];
    let market = Marketplace::try_new(sources.clone(), cache.clone(), approved.clone()).unwrap();
    let report = market
        .search(SearchRequest {
            source: None,
            query: None,
            mode: SearchMode::Refresh,
            now: 1,
        })
        .unwrap();
    assert_eq!(report.failures.len(), 0, "{:?}", report.failures);
    let offline = ix_marketplace::NativeFetcher::new();
    let provider = CatalogArtifacts::new(
        &sources,
        &cache,
        &offline,
        ArtifactLimits::default(),
        ArtifactAccess::Offline,
    );
    let registration = provider
        .registration(ArtifactRequest {
            scope: &fixture.catalog.scope,
            identity: &identity,
            origin: &ArtifactOrigin::Catalog,
        })
        .unwrap();
    let fields = receipt_fields(&mut snapshot);
    fields.extend(
        json!({"party":"first_party","review":null,"registration":registration,
        "assignments":[environment]})
        .as_object()
        .unwrap()
        .clone(),
    );
    fs::write(&path, snapshot.to_string()).unwrap();
    let installer = Installer::new(
        fixture.catalog.scope.clone(),
        &provider,
        &fixture.trust,
        Some(&fixture.admission),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    assert_eq!(installer.bindings().unwrap().len(), 1);
    let current = installer.list().unwrap().pop().unwrap();
    assert_eq!(current.party, ix_marketplace::ModuleOrigin::FirstParty);
    assert_eq!(
        serde_json::to_value(current.assignments).unwrap(),
        json!([environment])
    );
    *snapshot
        .pointer_mut("/receipts/0/assignments/0/environment")
        .unwrap() = json!(["METER_HOME", "EXTRA_SECRET"]);
    fs::write(&path, snapshot.to_string()).unwrap();
    assert_eq!(
        installer.list().unwrap().pop().unwrap().ineligible,
        Some(LifecycleCode::TrustDenied)
    );
    assert_eq!(installer.bindings().unwrap(), Vec::new());
}

#[cfg(not(feature = "catalog-writer-draft"))]
#[test]
#[trace("FR-060-AC-7")]
fn receipt_window_denies_catalog_install_before_the_first_write() {
    let fixture = Fixture::new();
    let package = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    let lock = fixture.lock(&[&package]);
    let before = fixture::files(&fixture.root);
    let err = add(&installer, lock, true, &Uninterrupted).unwrap_err();
    assert_eq!(err.code(), LifecycleCode::RollbackIncompatible);
    assert_eq!(fixture::files(&fixture.root), before);
}

#[test]
#[trace("FR-060-AC-4", "FR-060-AC-8")]
fn receipt_window_rejects_partial_and_mismatched_extensions() {
    let fixture = Fixture::new();
    let (path, snapshot) = linked_receipt(&fixture);
    let installer = fixture.installer();
    for shape in [
        json!({"registration":null}),
        json!({"registration":null, "review":null, "party":"community"}),
        json!({"registration":[0,1], "review":null}),
        json!({"extra":null}),
    ] {
        let mut broken = snapshot.clone();
        receipt_fields(&mut broken).extend(shape.as_object().unwrap().clone());
        fs::write(&path, broken.to_string()).unwrap();
        let before = fixture::files(&fixture.root);
        assert_eq!(
            installer.list().unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(
            installer.reclaim().unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(fixture::files(&fixture.root), before);
    }
}

#[test]
#[trace("FR-202-AC-1")]
fn approval_refuses_a_changed_review_with_the_same_digest() {
    let fixture = Fixture::new();
    let package = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let index = |reviewer: &str| {
        fixture.edit_index(|index| {
            let entry = index
                .pointer_mut("/entries/0")
                .unwrap()
                .as_object_mut()
                .unwrap();
            entry.insert(
                "review".into(),
                json!({"reviewer": reviewer, "date":"2026-11-18"}),
            );
        });
    };
    index("Reviewer A");
    let installer = fixture.installer();
    let lock = fixture.lock(&[&package]);
    let plan = installer.plan(lock, true, None).unwrap();
    let request = plan.requests().next().unwrap();
    assert_eq!(
        plan.review(&request.identity.module).unwrap().reviewer,
        "Reviewer A"
    );
    let approval = plan.authorize(|_| true).unwrap();
    index("Reviewer B");
    let error = installer
        .install(
            &plan,
            &approval,
            None,
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap_err();
    assert_eq!(error.code(), LifecycleCode::ApprovalRequired);
    assert!(installer.list().unwrap().is_empty());
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-061-AC-3", "FR-061-AC-4", "FR-116-AC-2", "FR-116-AC-3")]
fn offline_local_install_verifies_raw_bytes_and_rejects_unsafe_packages() {
    let fixture = Fixture::new();
    let package = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    let lock = fixture.lock(&[&package]);
    let plan = installer.plan(lock, true, None).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    fs::write(&package.path, b"substituted archive").unwrap();
    assert_eq!(
        installer
            .install(
                &plan,
                &approval,
                None,
                ArtifactAccess::Offline,
                &Uninterrupted
            )
            .unwrap_err()
            .code(),
        LifecycleCode::ArtifactMismatch,
    );
    assert!(installer.list().unwrap().is_empty());

    let unsafe_archive = package.with_symlink();
    let lock = fixture.lock(&[&unsafe_archive]);
    let plan = installer.plan(lock, true, None).unwrap();
    assert_eq!(
        installer
            .install(
                &plan,
                &plan.authorize(|_| true).unwrap(),
                None,
                ArtifactAccess::Offline,
                &Uninterrupted
            )
            .unwrap_err()
            .code(),
        LifecycleCode::UnsafeArtifact,
    );
    assert!(installer.list().unwrap().is_empty());

    let package = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let lock = fixture.lock(&[&package]);
    add(&installer, lock.clone(), false, &Uninterrupted).unwrap();
    let node = lock.artifacts().first().unwrap();
    let key = &node.contributions().first().unwrap().key;
    assert_eq!(
        installer
            .select(&node.identity().module, key)
            .unwrap_err()
            .code(),
        LifecycleCode::ModuleInactive
    );
    let result = add(&installer, lock.clone(), true, &Uninterrupted).unwrap();
    assert_eq!(result.phase, CommitPhase::Active);
    let rows = installer.list().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows.first().unwrap().receipt,
        *result.receipts.first().unwrap()
    );
    assert_eq!(
        installer
            .select(&node.identity().module, key)
            .unwrap()
            .receipt,
        rows.first().unwrap().receipt
    );
}

#[test]
#[trace(
    "FR-062-AC-1",
    "FR-062-AC-4",
    "FR-062-AC-6",
    "FR-064-AC-1",
    "FR-119-AC-1"
)]
fn exact_approval_upgrade_rollback_and_removal() {
    let fixture = Fixture::new();
    let first = LinkRelease::publish(&fixture, "tool", "1.0.0", Manifest::command("tool"));
    let second = LinkRelease::publish(&fixture, "tool", "2.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    let (first_lock, first_capture) = first.capture(&installer, &fixture.catalog).unwrap();
    let (second_lock, second_capture) = second.capture(&installer, &fixture.catalog).unwrap();
    let v1 = installer
        .plan(first_lock, true, Some(&first_capture))
        .unwrap();
    let v2 = installer
        .plan(second_lock, true, Some(&second_capture))
        .unwrap();
    let first_approval = v1.authorize(|_| true).unwrap();
    assert_eq!(
        installer
            .install(
                &v2,
                &first_approval,
                Some(second_capture),
                ArtifactAccess::Offline,
                &Uninterrupted
            )
            .unwrap_err()
            .code(),
        LifecycleCode::ApprovalRequired,
    );
    assert_eq!(installer.list().unwrap().len(), 0);
    let initial = installer
        .install(
            &v1,
            &first_approval,
            Some(first_capture),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    let bound = installer.bindings().unwrap().into_iter().next().unwrap();
    let upgraded = second
        .install(&installer, &fixture.catalog, true, &Uninterrupted)
        .unwrap();
    assert_eq!(installer.list().unwrap().len(), 2);
    assert_eq!(
        installer.authorize(&bound).err().unwrap().code(),
        LifecycleCode::ActivationStale
    );
    let retry = second
        .install(&installer, &fixture.catalog, true, &Uninterrupted)
        .unwrap();
    assert_eq!(retry.phase, CommitPhase::Unchanged);
    assert_eq!(retry.generation, upgraded.generation);
    let backed = receipt_action(&installer, ReceiptAction::Rollback, &initial.receipts).unwrap();
    assert_eq!(backed.phase, CommitPhase::Active);
    assert_ne!(
        installer
            .bindings()
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
            .activation,
        bound.activation
    );
    let removed = receipt_action(&installer, ReceiptAction::Uninstall, &upgraded.receipts).unwrap();
    let absent = receipt_action(&installer, ReceiptAction::Uninstall, &upgraded.receipts).unwrap();
    assert_eq!(absent.phase, CommitPhase::Unchanged);
    assert_eq!(removed.generation, absent.generation);
}

#[test]
#[trace(
    "FR-063-AC-1",
    "FR-063-AC-2",
    "FR-063-AC-3",
    "FR-063-AC-8",
    "FR-063-AC-9"
)]
fn interrupted_publication_and_retirement_have_distinct_reopen_outcomes() {
    for (fault, error, pending) in [
        (
            FailurePoint::Staged,
            LifecycleCode::StorageUnavailable,
            false,
        ),
        (
            FailurePoint::Prepared,
            LifecycleCode::StorageUnavailable,
            false,
        ),
        (
            FailurePoint::Installed,
            LifecycleCode::StorageUnavailable,
            false,
        ),
        (
            FailurePoint::ReferenceSync,
            LifecycleCode::PublicationUncertain,
            true,
        ),
        (
            FailurePoint::RetireRemove,
            LifecycleCode::RetirementUnconfirmed,
            true,
        ),
        (
            FailurePoint::RetireSync,
            LifecycleCode::RetirementUnconfirmed,
            false,
        ),
    ] {
        let fixture = Fixture::new();
        let first = LinkRelease::publish(&fixture, "tool", "1.0.0", Manifest::command("tool"));
        let second = LinkRelease::publish(&fixture, "tool", "2.0.0", Manifest::command("tool"));
        let installer = fixture.installer();
        first
            .install(&installer, &fixture.catalog, true, &Uninterrupted)
            .unwrap();
        let original = installer.bindings().unwrap().into_iter().next().unwrap();
        let outcome = second
            .install(&installer, &fixture.catalog, true, &Fault(fault))
            .unwrap_err();
        assert_eq!(outcome.code(), error);
        let reopened = fixture.installer();
        let unpublished = matches!(fault, FailurePoint::Staged | FailurePoint::Prepared);
        if pending {
            assert_eq!(
                reopened.list().unwrap_err().code(),
                LifecycleCode::PublicationUncertain
            );
            assert_eq!(
                reopened
                    .repair(&Fault(FailurePoint::ReferenceSync))
                    .unwrap_err()
                    .code(),
                LifecycleCode::PublicationUncertain
            );
        } else if unpublished {
            assert_eq!(reopened.list().unwrap().len(), 1);
        } else {
            assert_eq!(reopened.list().unwrap().len(), 2);
            assert_eq!(outcome.committed().unwrap().phase, CommitPhase::Installed);
        }
        reopened.repair(&Uninterrupted).unwrap();
        assert_eq!(
            reopened.bindings().unwrap().into_iter().next().unwrap(),
            original
        );
        let repaired = reopened.repair(&Uninterrupted).unwrap();
        assert_eq!(
            repaired.generation,
            reopened.scope_plan().unwrap().generation()
        );
        assert_eq!(
            reopened.list().unwrap().len(),
            if unpublished { 1 } else { 2 }
        );
    }
}

/// Requests cancellation once the selected boundary is reached.
struct Cancel {
    when: FailurePoint,
    cancelled: Cell<bool>,
}
impl LifecycleControl for Cancel {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == self.when {
            self.cancelled.set(true);
        }
        Ok(())
    }
    fn cancelled(&self) -> bool {
        self.cancelled.get()
    }
}

#[test]
#[trace("FR-062-AC-3", "FR-063-AC-4")]
fn same_predecessor_writers_cannot_both_publish_and_cancellation_has_two_boundaries() {
    let fixture = Fixture::new();
    let left = &LinkRelease::publish(&fixture, "tool", "1.0.0", Manifest::command("tool"));
    let right = &LinkRelease::publish(&fixture, "tool", "2.0.0", Manifest::command("tool"));
    let barrier = Barrier::new(2);
    let codes = std::thread::scope(|threads| {
        let run = |release: &LinkRelease<'_>| {
            let installer = fixture.installer();
            let (lock, candidate) = release.capture(&installer, &fixture.catalog).unwrap();
            let plan = installer.plan(lock, true, Some(&candidate)).unwrap();
            barrier.wait();
            installer
                .install(
                    &plan,
                    &plan.authorize(|_| true).unwrap(),
                    Some(candidate),
                    ArtifactAccess::Offline,
                    &Uninterrupted,
                )
                .map(|_| ())
                .map_err(|error| error.code())
        };
        let left = threads.spawn(move || run(left));
        let right = threads.spawn(move || run(right));
        [left.join().unwrap(), right.join().unwrap()]
    });
    assert!(codes.contains(&Ok(())), "{codes:?}");
    assert!(
        codes.contains(&Err(LifecycleCode::ScopeChanged)),
        "{codes:?}"
    );

    let next = LinkRelease::publish(&fixture, "tool", "3.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    let rows = installer.list().unwrap();
    assert_eq!(rows.len(), 1);
    let winner = if codes[0].is_ok() { 1 } else { 2 };
    assert_eq!(rows.first().unwrap().artifact.version.major, winner);
    let first = installer.bindings().unwrap().into_iter().next().unwrap();
    let control = Cancel {
        when: FailurePoint::Installed,
        cancelled: Cell::new(false),
    };
    assert_eq!(
        next.install(&installer, &fixture.catalog, true, &control)
            .unwrap_err()
            .code(),
        LifecycleCode::OperationCancelled
    );
    assert_eq!(
        installer.bindings().unwrap().into_iter().next().unwrap(),
        first
    );
    let control = Cancel {
        when: FailurePoint::Activated,
        cancelled: Cell::new(false),
    };
    let activated = next
        .install(&installer, &fixture.catalog, true, &control)
        .unwrap();
    assert_eq!(activated.phase, CommitPhase::Active);
    let binding = installer.bindings().unwrap().into_iter().next().unwrap();
    assert_ne!(binding.activation, first.activation);
    let retry = next
        .install(&installer, &fixture.catalog, true, &Uninterrupted)
        .unwrap();
    assert_eq!(retry.generation, activated.generation);
    assert_eq!(installer.bindings().unwrap(), [binding]);
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-062-AC-6", "FR-117-AC-6")]
fn resolver_emitted_member_only_edge_binds_the_retained_receipt() {
    let fixture = Fixture::new();
    let child = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    fixture.publish("profile", "1.0.0", Manifest::profile("tool"));
    let retained = add(&installer, fixture.lock(&[&child]), false, &Uninterrupted).unwrap();
    fs::remove_file(&child.path).unwrap();
    let selection = fixture.catalog.resolve("profile");
    add(&installer, selection, true, &Uninterrupted).unwrap();
    let rows = installer.list().unwrap();
    let id = rows
        .iter()
        .find(|row| row.artifact.module.name() == "tool")
        .unwrap()
        .receipt;
    assert_eq!(&retained.receipts, &[id]);
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Uninstall, &[id])
            .unwrap_err()
            .code(),
        LifecycleCode::DependencyInUse
    );
}

#[test]
#[trace("FR-118-AC-1", "FR-118-AC-2", "FR-118-AC-4")]
fn local_links_capture_bytes_and_track_provenance_independently() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let one = fixture.link_dir("one");
    let two = fixture.link_dir("two");
    let first = installer.capture_link(&one, &Uninterrupted).unwrap();
    let second = installer.capture_link(&two, &Uninterrupted).unwrap();
    assert_eq!(first.digest(), second.digest());
    let package = Package::linked(first.digest());
    let lock = fixture.lock(&[&package]);
    let first_plan = installer.plan(lock.clone(), true, Some(&first)).unwrap();
    fs::write(one.join("payload.txt"), "substitution").unwrap();
    let first = installer
        .install(
            &first_plan,
            &first_plan.authorize(|_| true).unwrap(),
            Some(first),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    let binding = installer.bindings().unwrap().into_iter().next().unwrap();
    let (contents, _pin) = installer
        .authorize(&binding)
        .unwrap()
        .start(|pin| Ok(fs::read_to_string(pin.content().join("payload.txt")).unwrap()))
        .unwrap();
    assert_eq!(contents, "approved fixture");
    let second_plan = installer.plan(lock, true, Some(&second)).unwrap();
    let second = installer
        .install(
            &second_plan,
            &second_plan.authorize(|_| true).unwrap(),
            Some(second),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    assert_ne!(first.receipts, second.receipts);
    fixture.trust.revoke(&one);
    assert_eq!(
        receipt_action(&installer, ReceiptAction::Rollback, &first.receipts)
            .unwrap_err()
            .code(),
        LifecycleCode::TrustDenied
    );
    assert_eq!(
        installer
            .bindings()
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
            .receipt,
        *second.receipts.first().unwrap()
    );
}

#[test]
#[trace("FR-062-AC-8", "FR-060-AC-2")]
fn project_route_ownership_is_checked_by_user_writers_outside_the_project() {
    let fixture = Fixture::new();
    let package = LinkRelease::publish(&fixture, "tool", "1.0.0", Manifest::command("tool"));
    let scoped_fixture = fixture.project("project");
    let installer =
        scoped_fixture.installer(&fixture.trust, &fixture.admission, &fixture.reservations);
    let project_receipt = package
        .install(&installer, &scoped_fixture, true, &Uninterrupted)
        .unwrap();
    let user = fixture.installer();
    let refusal = package
        .install(&user, &fixture.catalog, true, &Uninterrupted)
        .unwrap_err();
    assert_eq!(refusal.code(), LifecycleCode::ActivationRejected);
    assert_eq!(refusal.cause(), Some(LifecycleCause::RouteConflict));
    assert_eq!(user.bindings().unwrap(), [] as [ContributionBinding; 0]);
    assert_eq!(
        installer
            .bindings()
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
            .receipt,
        *project_receipt.receipts.first().unwrap()
    );
}

#[test]
#[trace("FR-063-AC-6", "FR-064-AC-2")]
fn reclamation_preserves_staging_and_live_objects() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let directory = fixture.link_dir("one");
    let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let staged = link.captured_content();
    fixture.installer().reclaim().unwrap();
    assert!(staged.join("payload.txt").is_file());

    let package = Package::linked(link.digest());
    let plan = installer
        .plan(fixture.lock(&[&package]), true, Some(&link))
        .unwrap();
    let result = installer
        .install(
            &plan,
            &plan.authorize(|_| true).unwrap(),
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    let binding = installer.bindings().unwrap().into_iter().next().unwrap();
    let (pinned, pin) = installer
        .authorize(&binding)
        .unwrap()
        .start(|artifact| Ok(artifact.content().to_owned()))
        .unwrap();
    receipt_action(&installer, ReceiptAction::Uninstall, &result.receipts).unwrap();
    fixture.installer().reclaim().unwrap();
    assert!(pinned.join("payload.txt").is_file());
    drop(pin);
    fixture.installer().reclaim().unwrap();
    assert!(!pinned.exists());
}

#[test]
#[trace("FR-063-AC-3", "FR-063-AC-8")]
fn fresh_process_recovers_either_surviving_reference() {
    for use_predecessor in [true, false] {
        let fixture = Fixture::new();
        let first = LinkRelease::publish(&fixture, "tool", "1.0.0", Manifest::command("tool"));
        let second = LinkRelease::publish(&fixture, "tool", "2.0.0", Manifest::command("tool"));
        let installer = fixture.installer();
        let previous = first
            .install(&installer, &fixture.catalog, true, &Uninterrupted)
            .unwrap();
        let interruption = second
            .install(
                &installer,
                &fixture.catalog,
                true,
                &Fault(FailurePoint::ReferenceSync),
            )
            .unwrap_err();
        assert_eq!(interruption.code(), LifecycleCode::PublicationUncertain);
        let scope = fixture.scope_directory();
        let reference = scope.join("current.json");
        if use_predecessor {
            fs::write(
                &reference,
                json!({"version": 1, "id": previous.generation}).to_string(),
            )
            .unwrap();
        }
        let expected = fs::read(&reference).unwrap();
        run_child("repair_child", &fixture.root);
        assert_eq!(fs::read(&reference).unwrap(), expected);
        assert!(!scope.join("intent.json").exists());
        assert_eq!(
            installer.list().unwrap().len(),
            if use_predecessor { 1 } else { 2 }
        );
    }
}

#[test]
fn repair_child() {
    in_child(|_, installer| {
        assert_eq!(
            installer.list().unwrap_err().code(),
            LifecycleCode::PublicationUncertain
        );
        assert_eq!(
            installer.repair(&Uninterrupted).unwrap().phase,
            CommitPhase::Repaired
        );
        assert_eq!(installer.bindings().unwrap().len(), 1);
    });
}
