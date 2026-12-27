// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The state that a listing reports for each retained receipt (FR-208).
//!
//! The production link installer captures local bytes and commits each fixture.
//! The unsupported input changes only the committed format field.

use std::fs;
use std::path::Path;

use ix_marketplace::lifecycle::{
    ArtifactAccess, FailurePoint, HistoryReason, LifecycleCode, ReceiptAction, ReceiptId,
    ReceiptState, Uninterrupted,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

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

/// Removes what version 1 of a stored generation does not have. An empty scope has none.
pub(super) fn to_version_one(generation: &mut Value) {
    generation["version"] = json!(1);
    generation.as_object_mut().unwrap().remove("history");
}

fn listed(site: &Fixture) -> Vec<(ReceiptId, ReceiptState)> {
    let rows = site.installer().list().unwrap();
    rows.into_iter()
        .map(|row| {
            let unknown = row.state == ReceiptState::Unknown;
            assert_eq!(
                row.reason,
                unknown.then_some(HistoryReason::HistoryUnrecorded)
            );
            assert_eq!(row.activation.is_some(), row.state == ReceiptState::Active);
            assert_eq!(row.ineligible, None);
            (row.receipt, row.state)
        })
        .collect()
}

#[test]
#[trace("FR-208-AC-1", "FR-062-AC-3")]
fn a_receipt_is_installed_then_active_then_superseded() {
    let site = Fixture::new();
    let first = install(&site, &site.link_dir("first"), false);
    assert_eq!(listed(&site), [(first, ReceiptState::Installed)]);
    receipt_action(&site.installer(), ReceiptAction::Rollback, &[first]).unwrap();
    assert_eq!(listed(&site), [(first, ReceiptState::Active)]);

    let second = install(&site, &site.link_dir("second"), true);
    let replaced = [
        (first, ReceiptState::Superseded),
        (second, ReceiptState::Active),
    ];
    assert_eq!(listed(&site), replaced);

    // A receipt that was never active is not superseded by the removal of the active one.
    let unused = install(&site, &site.link_dir("unused"), false);
    receipt_action(&site.installer(), ReceiptAction::Uninstall, &[second]).unwrap();
    assert_eq!(
        listed(&site),
        [
            (first, ReceiptState::Superseded),
            (unused, ReceiptState::Installed),
        ]
    );
    receipt_action(&site.installer(), ReceiptAction::Uninstall, &[first]).unwrap();
    assert_eq!(listed(&site), [(unused, ReceiptState::Installed)]);
}

#[test]
#[trace("FR-062-AC-4", "FR-208-AC-4")]
fn a_version_one_receipt_has_no_recorded_history_until_it_is_activated() {
    let site = Fixture::new();
    let inactive = install(&site, &site.link_dir("inactive"), false);
    let selected = install(&site, &site.link_dir("selected"), true);
    for entry in fs::read_dir(site.scope_directory().join("generations")).unwrap() {
        let path = entry.unwrap().path();
        let mut generation = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        to_version_one(&mut generation);
        fs::write(path, generation.to_string()).unwrap();
    }
    let original = files(&site.root);
    let former = [
        (inactive, ReceiptState::Unknown),
        (selected, ReceiptState::Active),
    ];
    assert_eq!(listed(&site), former);
    let wire = serde_json::to_value(site.installer().list().unwrap()).unwrap();
    assert_eq!(wire.pointer("/0/state"), Some(&json!("unknown")));
    assert_eq!(
        wire.pointer("/0/reason"),
        Some(&json!("history_unrecorded"))
    );
    assert_eq!(files(&site.root), original);

    let added = install(&site, &site.link_dir("added"), false);
    assert_eq!(
        listed(&site),
        [former[0], former[1], (added, ReceiptState::Installed)]
    );
    receipt_action(&site.installer(), ReceiptAction::Rollback, &[inactive]).unwrap();
    assert_eq!(
        listed(&site),
        [
            (inactive, ReceiptState::Active),
            (selected, ReceiptState::Superseded),
            (added, ReceiptState::Installed),
        ]
    );
}

#[test]
#[trace("FR-208-AC-2", "FR-062-AC-4", "FR-063-AC-3", "FR-063-AC-9")]
fn an_interrupted_rollback_swaps_both_states_or_neither() {
    for point in [
        FailurePoint::Staged,
        FailurePoint::DirectorySync,
        FailurePoint::GenesisReferenceSync,
        FailurePoint::EnrollmentSync,
        FailurePoint::ContentSync,
        FailurePoint::Prepared,
        FailurePoint::ReferenceSync,
        FailurePoint::RetireRemove,
        FailurePoint::RetireSync,
        FailurePoint::Installed,
        FailurePoint::Activated,
    ] {
        let site = Fixture::new();
        let first = install(&site, &site.link_dir("first"), true);
        let latest = install(&site, &site.link_dir("second"), true);
        let former = [
            (first, ReceiptState::Superseded),
            (latest, ReceiptState::Active),
        ];
        let swapped = [
            (first, ReceiptState::Active),
            (latest, ReceiptState::Superseded),
        ];
        assert_eq!(listed(&site), former);
        let installer = site.installer();
        let plan = installer
            .receipt_plan(ReceiptAction::Rollback, &[first])
            .unwrap();
        let approval = plan.authorize(|_| true).unwrap();
        let result = installer.rollback(&plan, &approval, &Fault(point));
        match point {
            FailurePoint::Prepared => {
                assert!(result.is_err());
                assert_eq!(listed(&site), former);
            }
            FailurePoint::ReferenceSync | FailurePoint::RetireRemove => {
                assert!(result.is_err());
                assert_eq!(
                    site.installer().list().unwrap_err().code(),
                    LifecycleCode::PublicationUncertain
                );
                site.installer().repair(&Uninterrupted).unwrap();
                assert_eq!(listed(&site), swapped);
            }
            FailurePoint::RetireSync => {
                assert!(result.is_err());
                assert_eq!(listed(&site), swapped);
            }
            _ => {
                let expected = if result.is_ok() { swapped } else { former };
                assert_eq!(listed(&site), expected, "{point:?}");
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
