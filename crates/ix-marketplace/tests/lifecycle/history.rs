// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped generation v1 listing evidence under the pinned reader (FR-208).
//!
//! The production link installer captures local bytes and commits this fixture.
//! A v1 reader cannot distinguish the previous selection from a never-used link.
//! The unsupported input changes only the committed format field.

use std::fs;
use std::path::Path;

use ix_marketplace::lifecycle::{
    ArtifactAccess, FailurePoint, HistoryReason, LifecycleCode, Publication, ReceiptAction,
    ReceiptId, ReceiptState, Uninterrupted,
};
use ix_trace_rs::trace;
use serde_json::json;

use super::fixture::{Fault, Fixture, Package, files, receipt_action};

fn install(site: &Fixture, path: &Path, activate: bool) -> ReceiptId {
    let installer = site.installer();
    let link = installer.capture_link(path, &Uninterrupted).unwrap();
    let package = Package::linked(link.digest());
    let plan = installer
        .plan(site.lock(&[&package]), activate, Some(&link))
        .unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let result = installer
        .install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    *result.receipts.first().unwrap()
}

#[test]
#[trace("FR-208-AC-3")]
fn revocation_changes_eligibility_without_erasing_selection() {
    let site = Fixture::new();
    let directory = site.link_dir("revoked");
    let selected = install(&site, &directory, true);
    let before = files(&site.root);
    let previous = site.installer().list().unwrap().pop().unwrap();
    assert_eq!(previous.state, ReceiptState::Active);
    assert_eq!(previous.ineligible, None);
    site.trust.revoke(&directory);
    let current = site.installer().list().unwrap().pop().unwrap();
    assert_eq!(current.receipt, selected);
    assert_eq!(current.state, ReceiptState::Active);
    assert!(current.activation.is_some());
    assert_eq!(current.activation, previous.activation);
    assert_eq!(current.ineligible, Some(LifecycleCode::TrustDenied));
    let wire = serde_json::to_value(&current).unwrap();
    assert_eq!(wire.get("state"), Some(&json!("active")));
    assert_eq!(wire.get("ineligible"), Some(&json!("trust_denied")));
    assert!(!wire.as_object().unwrap().contains_key("reason"));
    assert_eq!(files(&site.root), before);
}

#[test]
#[trace("FR-060-AC-7", "FR-062-AC-4", "FR-208-AC-4")]
fn an_unselected_v1_link_has_no_recorded_history_until_selected() {
    let site = Fixture::new();
    let id = install(&site, &site.link_dir("inactive"), false);
    let original = files(&site.root);
    let before = site.installer().list().unwrap().pop().unwrap();
    assert_eq!(before.state, ReceiptState::Unknown);
    assert_eq!(before.reason, Some(HistoryReason::HistoryUnrecorded));
    assert!(before.activation.is_none());
    let wire = serde_json::to_value(&before).unwrap();
    assert_eq!(wire.get("state"), Some(&json!("unknown")));
    assert_eq!(wire.get("reason"), Some(&json!("history_unrecorded")));
    assert_eq!(files(&site.root), original);

    let activated = receipt_action(&site.installer(), ReceiptAction::Rollback, &[id]).unwrap();
    let after = site.installer().list().unwrap().pop().unwrap();
    assert_eq!(after.receipt, id);
    assert_eq!(after.state, ReceiptState::Active);
    assert_eq!(after.reason, None);
    assert!(after.activation.is_some());
    assert_eq!(after.ineligible, None);
    assert_v1(&site, &activated);
}

fn assert_v1(site: &Fixture, publication: &Publication) {
    let path = site
        .scope_directory()
        .join("generations")
        .join(format!("{}.json", publication.generation));
    let stored: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(stored.get("version"), Some(&json!(1)));
    assert_eq!(stored.as_object().unwrap().len(), 5);
}

#[test]
#[trace("FR-062-AC-4", "FR-063-AC-3", "FR-063-AC-9")]
fn rollback_never_exposes_a_mixed_selection_or_invents_v1_history() {
    for point in [
        FailurePoint::Prepared,
        FailurePoint::ReferenceSync,
        FailurePoint::RetireRemove,
        FailurePoint::RetireSync,
    ] {
        let site = Fixture::new();
        let former = install(&site, &site.link_dir("first"), true);
        let latest = install(&site, &site.link_dir("second"), true);
        assert_ne!(former, latest);
        let installer = site.installer();
        let plan = installer
            .receipt_plan(ReceiptAction::Rollback, &[former])
            .unwrap();
        let approval = plan.authorize(|_| true).unwrap();
        assert!(installer.rollback(&plan, &approval, &Fault(point)).is_err());
        let fresh = site.installer().list();
        if matches!(
            point,
            FailurePoint::ReferenceSync | FailurePoint::RetireRemove
        ) {
            assert_eq!(
                fresh.unwrap_err().code(),
                LifecycleCode::PublicationUncertain
            );
            continue;
        }
        let visible = fresh.unwrap();
        let expected = if point == FailurePoint::Prepared {
            latest
        } else {
            former
        };
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().any(|row| row.receipt == former));
        assert!(visible.iter().any(|row| row.receipt == latest));
        for row in visible {
            assert_eq!(row.ineligible, None);
            if row.receipt == expected {
                assert_eq!(row.state, ReceiptState::Active);
                assert!(row.activation.is_some());
                assert_eq!(row.reason, None);
            } else {
                assert_eq!(row.state, ReceiptState::Unknown);
                assert!(row.activation.is_none());
                assert_eq!(row.reason, Some(HistoryReason::HistoryUnrecorded));
            }
        }
    }
}

#[test]
#[trace("FR-208-AC-5")]
fn unsupported_generation_cannot_be_listed_or_mutated() {
    let site = Fixture::new();
    let (path, mut generation) = super::linked_receipt(&site);
    let installer = site.installer();
    let id = installer.list().unwrap().pop().unwrap().receipt;
    let removal = installer
        .receipt_plan(ReceiptAction::Uninstall, &[id])
        .unwrap();
    let approval = removal.authorize(|_| true).unwrap();
    generation
        .as_object_mut()
        .unwrap()
        .insert("version".to_owned(), json!(99));
    fs::write(path, generation.to_string()).unwrap();
    let before = files(&site.root);
    assert_eq!(
        installer.list().unwrap_err().code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(files(&site.root), before);
    assert_eq!(
        installer
            .uninstall(&removal, &approval, &Uninterrupted)
            .unwrap_err()
            .code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(files(&site.root), before);
}
