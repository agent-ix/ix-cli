// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Deterministically interleave two real writers around the host's resolution and approval.

#![allow(clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(
    dead_code,
    reason = "only scope publication and catalog planning are used here"
)]
mod fixture;

use fixture::{Fixture, Manifest, Package, files, receipt_action};
use ix_marketplace::lifecycle::{
    ArtifactAccess, LifecycleCode, ReceiptAction, ReceiptId, Uninterrupted,
};
use ix_trace_rs::trace;

fn select(site: &Fixture, directory: &str) -> ReceiptId {
    let installer = site.installer();
    let link = installer
        .capture_link(&site.link_dir(directory), &Uninterrupted)
        .unwrap();
    let lock = site.lock(&[&Package::linked(link.digest())]);
    let plan = installer.plan(lock, true, Some(&link)).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let publication = installer
        .install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    *publication.receipts.first().unwrap()
}

#[test]
#[trace("FR-062-AC-3", "FR-188-AC-2", "FR-188-AC-5")]
fn resolution_and_fallback_cannot_rebase_the_selection_onto_another_writer() {
    let site = Fixture::new();
    let first = select(&site, "first");
    let installer = site.installer();
    let (baseline, before) = installer.list_snapshot().unwrap();
    assert!(
        before
            .iter()
            .any(|row| row.receipt == first && row.activation.is_some())
    );
    let package = site.publish("linked", "2.0.0", Manifest::command("linked"));
    let lock = site.lock(&[&package]);
    let planned = installer.plan_update(&baseline, lock.clone()).unwrap();
    assert_eq!(planned.scope(), &baseline);
    assert!(planned.activates());
    let approval = planned.authorize(|_| true).unwrap();

    // A different command commits while the first command resolves metadata
    // or drops a held module from its previously approved selection.
    let second = select(&site, "intervening");
    assert_ne!(first, second);
    let untouched = files(&site.root);
    let error = installer.plan_update(&baseline, lock.clone()).unwrap_err();
    assert_eq!(error.code(), LifecycleCode::ScopeChanged);
    assert!(error.committed().is_none());
    assert_eq!(files(&site.root), untouched);
    let (fresh, current) = installer.list_snapshot().unwrap();
    assert!(
        current
            .iter()
            .any(|row| row.receipt == second && row.activation.is_some())
    );
    let replanned = installer.plan_update(&fresh, lock.clone()).unwrap();
    assert_ne!(planned.scope(), replanned.scope());
    let refused = installer
        .install(
            &replanned,
            &approval,
            None,
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap_err();
    assert_eq!(refused.code(), LifecycleCode::ApprovalRequired);
    assert_eq!(files(&site.root), untouched);

    // An ABA rollback restores the original receipt but cannot revive its selection.
    receipt_action(&installer, ReceiptAction::Rollback, &[first]).unwrap();
    let (restored, rows) = installer.list_snapshot().unwrap();
    assert!(
        rows.iter()
            .any(|row| row.receipt == first && row.activation.is_some())
    );
    assert_ne!(baseline.generation(), restored.generation());
    assert_eq!(
        installer.plan_update(&baseline, lock).unwrap_err().code(),
        LifecycleCode::ScopeChanged
    );
}

#[test]
#[trace("FR-062-AC-3")]
fn equal_generation_numbers_in_distinct_projects_do_not_authorize_a_move() {
    let site = Fixture::new();
    let alpha = site.project("alpha");
    let beta = site.project("beta");
    let first = alpha.installer(&site.trust, &site.admission, &site.reservations);
    let second = beta.installer(&site.trust, &site.admission, &site.reservations);
    let (baseline, _) = first.list_snapshot().unwrap();
    let (current, _) = second.list_snapshot().unwrap();
    assert_eq!(baseline.generation(), current.generation());
    let package = site.publish("probe", "2.0.0", Manifest::command("probe"));
    let plan = second.plan_update(&baseline, beta.lock(&[&package]));
    assert_eq!(plan.unwrap_err().code(), LifecycleCode::ScopeChanged);
}
