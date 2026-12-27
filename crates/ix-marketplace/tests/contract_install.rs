// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Installer authority, private state boundaries and exact retained contributions.

#![cfg(unix)]
#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(
    dead_code,
    reason = "this target exercises installation and recovery only"
)]
mod fixture;

use std::fs;
use std::os::unix::fs::symlink;

use fixture::{Fixture, Package};
use ix_marketplace::lifecycle::{
    ArtifactAccess, ContributionBinding, FailurePoint, LifecycleCode, LifecycleControl,
    Publication, ReceiptAction, Uninterrupted,
};
use ix_trace_rs::trace;

fn linked(fixture: &Fixture) -> Publication {
    let installer = fixture.installer();
    let link = installer
        .capture_link(&fixture.link_dir("one"), &Uninterrupted)
        .unwrap();
    let lock = fixture.lock(&[&Package::linked(link.digest())]);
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
        .unwrap()
}

#[test]
#[trace("FR-063-AC-11")]
fn cleanup_never_follows_a_redirected_store_directory() {
    for directory in ["staging", "content", "pins"] {
        let fixture = Fixture::new();
        let installer = fixture.installer();
        let publication = linked(&fixture);
        let root = fixture.root.join("module-lifecycle/v1");
        let external = fixture.root.parent().unwrap().join("unrelated");
        let target = root.join(directory);
        let candidate = if directory == "staging" {
            let stage = target.join("candidate-deploy");
            fs::create_dir_all(&stage).unwrap();
            fs::write(stage.join("owner.lock"), []).unwrap();
            stage
        } else {
            fixture.installed_manifest().parent().unwrap().to_owned()
        };
        fixture::receipt_action(&installer, ReceiptAction::Uninstall, &publication.receipts)
            .unwrap();
        fs::rename(&target, &external).unwrap();
        symlink(&external, &target).unwrap();
        let sentinel = if directory == "content" {
            external.join(candidate.file_name().unwrap())
        } else {
            candidate
        };
        let sentinel = sentinel.join("sentinel");
        fs::write(&sentinel, b"retain").unwrap();
        let result = installer.reclaim();
        assert_eq!(fs::read(&sentinel).unwrap(), b"retain", "{directory}");
        assert!(result.is_err(), "redirected {directory} must fail closed");
    }
}

#[test]
#[trace("FR-063-AC-7", "FR-063-AC-11")]
fn a_free_lock_does_not_transfer_ownership_to_an_unrelated_directory() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    fixture.link_dir("abandoned");
    fixture::run_child("abandon_candidate", &fixture.root);
    let staging = fixture.root.join("module-lifecycle/v1/staging");
    let original = fs::read_dir(&staging)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let foreign = staging.join("candidate-ABC123");
    fs::create_dir(&foreign).unwrap();
    let sentinel = foreign.join("private");
    fs::write(&sentinel, b"retain").unwrap();
    let marker = foreign.join("owner.lock");
    fs::copy(original.join("owner.lock"), &marker).unwrap();
    installer.reclaim().unwrap();
    assert!(!original.exists());
    assert_eq!(fs::read(&sentinel).unwrap(), b"retain");
    fs::write(&marker, []).unwrap();
    installer.reclaim().unwrap();
    assert!(sentinel.is_file());
}

#[test]
#[trace("FR-063-AC-7")]
fn replacing_the_marker_cannot_release_a_live_capture() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let live = installer
        .capture_link(&fixture.link_dir("live"), &Uninterrupted)
        .unwrap();
    let staging = fixture.root.join("module-lifecycle/v1/staging");
    let stage = fs::read_dir(&staging)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let marker = stage.join("owner.lock");
    let original = fixture.root.join("displaced-owner");
    fs::rename(&marker, &original).unwrap();
    fs::copy(&original, &marker).unwrap();
    installer.reclaim().unwrap();
    assert!(stage.join("tree/manifest.json").is_file());
    drop(live);
}

#[test]
#[trace("FR-063-AC-6", "FR-063-AC-11")]
fn a_substituted_pin_file_cannot_unlock_a_running_tree() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let publication = linked(&fixture);
    let bindings = installer.bindings().unwrap();
    let (directory, lease) = installer
        .authorize(&bindings[0])
        .unwrap()
        .start(|pin| Ok(pin.content().to_path_buf()))
        .unwrap();
    let pin = fixture
        .root
        .join("module-lifecycle/v1/pins")
        .join(directory.file_name().unwrap());
    let original = fixture.root.join("displaced-pin");
    fs::rename(&pin, &original).unwrap();
    fs::copy(&original, &pin).unwrap();
    fixture::receipt_action(&installer, ReceiptAction::Uninstall, &publication.receipts).unwrap();
    installer.reclaim().unwrap();
    assert!(directory.join("manifest.json").is_file());
    drop(lease);
    installer.reclaim().unwrap();
    assert!(!directory.exists());
}

#[test]
#[trace("FR-063-AC-7")]
fn abandon_candidate() {
    fixture::in_child(|root, installer| {
        let candidate = installer
            .capture_link(&root.with_file_name("abandoned"), &Uninterrupted)
            .unwrap();
        // Simulate exit after a real capture, without TempDir's destructor.
        std::mem::forget(candidate);
    });
}

#[test]
#[trace("FR-062-AC-1", "FR-061-AC-3")]
fn a_grant_for_a_different_snapshot_or_action_cannot_authorize_identical_routes() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let directory = fixture.link_dir("one");
    let old = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let lock = fixture.lock(&[&Package::linked(old.digest())]);
    let old_plan = installer.plan(lock.clone(), true, Some(&old)).unwrap();
    let approval = old_plan.authorize(|_| true).unwrap();
    assert_eq!(
        old_plan.authorize(|_| false).err().unwrap().code(),
        LifecycleCode::ApprovalRequired
    );
    let inert = installer.plan(lock, false, Some(&old)).unwrap();
    let error = installer
        .install(
            &inert,
            &approval,
            Some(old),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap_err();
    assert_eq!(error.code(), LifecycleCode::ApprovalRequired);
    fs::write(directory.join("payload.txt"), b"another tree").unwrap();
    let new = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let lock = fixture.lock(&[&Package::linked(new.digest())]);
    let replacement = installer.plan(lock, true, Some(&new)).unwrap();
    let before = installer.scope_plan().unwrap();
    assert_eq!(
        installer
            .install(
                &replacement,
                &approval,
                Some(new),
                ArtifactAccess::Offline,
                &Uninterrupted
            )
            .unwrap_err()
            .code(),
        LifecycleCode::ApprovalRequired
    );
    assert_eq!(before, installer.scope_plan().unwrap());
    assert!(installer.list().unwrap().is_empty());
    assert_eq!(
        installer.bindings().unwrap(),
        [] as [ContributionBinding; 0]
    );
    assert!(!fixture.root.join("module-lifecycle/v1/content").exists());
}

#[test]
#[trace("FR-061-AC-3", "FR-062-AC-1", "FR-063-AC-1")]
fn trust_revoked_after_sealing_prevents_the_first_promotion() {
    use std::cell::Cell;
    struct Withdraw<'a> {
        fixture: &'a Fixture,
        directory: &'a std::path::Path,
        staged: Cell<bool>,
    }
    impl LifecycleControl for Withdraw<'_> {
        fn checkpoint(&self, point: FailurePoint) -> std::io::Result<()> {
            if point == FailurePoint::Staged {
                self.staged.set(true);
                self.fixture.trust.revoke(self.directory);
            }
            Ok(())
        }
    }
    let fixture = Fixture::new();
    let directory = fixture.link_dir("one").canonicalize().unwrap();
    let installer = fixture.installer();
    let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let plan = installer
        .plan(
            fixture.lock(&[&Package::linked(link.digest())]),
            true,
            Some(&link),
        )
        .unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let control = Withdraw {
        fixture: &fixture,
        directory: &directory,
        staged: Cell::new(false),
    };
    let before = installer.scope_plan().unwrap();
    let failure = installer
        .install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            &control,
        )
        .unwrap_err();
    assert!(control.staged.get());
    assert_eq!(failure.code(), LifecycleCode::TrustDenied);
    assert!(failure.committed().is_none());
    assert!(installer.list().unwrap().is_empty());
    assert_eq!(installer.scope_plan().unwrap(), before);
    assert_eq!(
        fs::read_dir(fixture.root.join("module-lifecycle/v1/content"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
#[trace("FR-063-AC-6", "FR-063-AC-11")]
fn an_unreferenced_content_name_requires_its_actual_sealed_tree_and_private_pin() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let publication = linked(&fixture);
    let manifest = fixture.installed_manifest();
    let content = manifest.parent().unwrap();
    let pin = fixture
        .root
        .join("module-lifecycle/v1/pins")
        .join(content.file_name().unwrap());
    let extra = content.join("unrelated");
    fs::write(&extra, b"retain").unwrap();
    fixture::receipt_action(&installer, ReceiptAction::Uninstall, &publication.receipts).unwrap();
    installer.reclaim().unwrap();
    assert_eq!(fs::read(&extra).unwrap(), b"retain");
    fs::remove_file(extra).unwrap();
    let alias = fixture.root.join("foreign-pin");
    fs::hard_link(pin, &alias).unwrap();
    installer.reclaim().unwrap();
    assert!(manifest.is_file());
    fs::remove_file(alias).unwrap();
    installer.reclaim().unwrap();
    assert!(!content.exists());
}
