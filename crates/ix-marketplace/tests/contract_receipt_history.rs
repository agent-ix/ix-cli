// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! A process can witness displacement even though the v1 generation omits that history.
//! Keep the FR-208-AC-1/2 new-writer claims open until the rollback reader can admit them.

#![allow(clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(
    dead_code,
    reason = "this target exercises only locally approved receipts"
)]
mod fixture;

use std::fs;

use fixture::{Fixture, Package, files};
use ix_marketplace::lifecycle::{
    ArtifactAccess, HistoryReason, ModuleLifecycleEvent as Event, ModulePhase, ReceiptAction,
    ReceiptId, ReceiptState, Uninterrupted,
};
use ix_trace_rs::trace;

fn retain(site: &Fixture, name: &str, activate: bool) -> ReceiptId {
    let installer = site.installer();
    let dir = site.link_dir(name);
    fs::write(dir.join("payload.txt"), name).unwrap();
    let link = installer.capture_link(&dir, &Uninterrupted).unwrap();
    let lock = site.lock(&[&Package::linked(link.digest())]);
    let plan = installer.plan(lock, activate, Some(&link)).unwrap();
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
#[trace("FR-208-AC-4", "FR-062-AC-4", "FR-207-AC-1")]
fn rollback_proves_displacement_but_reopening_v1_cannot_distinguish_two_inactive_histories() {
    let site = Fixture::new();
    let first = retain(&site, "first", true);
    let original_activation = site
        .installer()
        .list()
        .unwrap()
        .pop()
        .unwrap()
        .activation
        .unwrap();
    let never_selected = retain(&site, "staged", false);
    let second = retain(&site, "second", true);
    let mut events = Vec::new();
    let installer = site.installer();
    let plan = installer
        .receipt_plan(ReceiptAction::Rollback, &[first])
        .unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let result = installer
        .observed(&mut |event| events.push(event))
        .rollback(&plan, &approval, &Uninterrupted)
        .unwrap();
    let changes: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Module(change) => Some((change.subject.receipt, change.from, change.to)),
            _ => None,
        })
        .collect();
    assert_eq!(
        changes,
        [
            (Some(second), ModulePhase::Active, ModulePhase::Superseded),
            (Some(first), ModulePhase::Unknown, ModulePhase::Active),
        ]
    );
    let original = files(&site.root);
    let (scope, rows) = site.installer().list_snapshot().unwrap();
    assert_eq!(scope.generation(), result.generation);
    assert_eq!(rows.len(), 3);
    for id in [first, never_selected, second] {
        let row = rows.iter().find(|row| row.receipt == id).unwrap();
        let wire = serde_json::to_value(row).unwrap();
        if id == first {
            assert!(row.activation.is_some());
            assert_ne!(row.activation, Some(original_activation));
            assert_eq!(row.state, ReceiptState::Active);
            assert_eq!(wire["state"], "active");
            assert!(wire.get("reason").is_none());
        } else {
            assert!(row.activation.is_none());
            assert_eq!(row.state, ReceiptState::Unknown);
            assert_eq!(row.reason, Some(HistoryReason::HistoryUnrecorded));
            assert_eq!(wire["state"], "unknown");
            assert_eq!(wire["reason"], "history_unrecorded");
        }
    }
    assert_eq!(files(&site.root), original);
}
