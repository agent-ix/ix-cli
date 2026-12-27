// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! A prospective receipt-history writer must pass the pinned reader checkpoint first.

use std::fs;

use ix_marketplace::lifecycle::{
    CanonicalAdmission, LifecycleCode, ReceiptAction, ReceiptApproval, ReceiptPlan, Uninterrupted,
    rollback_guard,
};
use ix_trace_rs::trace;
use serde_json::json;

use super::canonical;
use super::fixture::{Fixture, files};

#[test]
#[trace("FR-208-AC-5", "FR-060-AC-7", "FR-060-AC-9", "FR-214-AC-11")]
fn history_outside_the_reader_window_cannot_be_published_or_silently_erased() {
    // Check the header and the extra field independently. A strict field
    // reader alone cannot reject an otherwise valid unsupported version.
    for (version, extended) in [(1, true), (2, true), (3, false), (3, true)] {
        let history = AlteredHistory::new(version, extended);
        assert_eq!(history.switch, LifecycleCode::StateInvalid);
        history.assert_refused(LifecycleCode::StateInvalid);
    }
}

/// The format of the draft catalog writer is known, and blocks a switch in every build.
#[test]
#[trace("FR-060-AC-9", "FR-214-AC-11")]
fn history_in_the_draft_catalog_format_blocks_a_switch() {
    let history = AlteredHistory::new(2, false);
    assert_eq!(history.switch, LifecycleCode::RollbackIncompatible);
    #[cfg(not(feature = "catalog-writer-draft"))]
    history.assert_refused(LifecycleCode::RollbackIncompatible);
}

/// A linked receipt whose generation another writer changed after approval of its removal.
struct AlteredHistory {
    site: Fixture,
    adapter: CanonicalAdmission,
    remove: ReceiptPlan,
    approval: ReceiptApproval,
    /// The refusal of a switch that was prepared before the change.
    switch: LifecycleCode,
}

impl AlteredHistory {
    fn new(version: u8, extended: bool) -> Self {
        let site = Fixture::new();
        canonical::native_link(&site);
        let scope = site.scope_directory();
        let pointer: serde_json::Value =
            serde_json::from_slice(&fs::read(scope.join("current.json")).unwrap()).unwrap();
        let file = scope
            .join("generations")
            .join(format!("{}.json", pointer["id"]));
        let mut generation: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let adapter = canonical::admission(&[]);
        let installer = canonical::installer(&site, &adapter);
        let id = installer.list().unwrap().pop().unwrap().receipt;
        let remove = installer
            .receipt_plan(ReceiptAction::Uninstall, &[id])
            .unwrap();
        let approval = remove.authorize(|_| true).unwrap();
        drop(installer);
        // Change only the disposable generation.
        let witness = rollback_guard(&site.root).unwrap();
        generation["version"] = json!(version);
        if extended {
            generation["activation_history"] = json!([id]);
        }
        fs::write(&file, serde_json::to_vec(&generation).unwrap()).unwrap();
        let proposed = files(&site.root);
        let switch = witness.confirm().unwrap_err().code();
        drop(witness);
        assert_eq!(files(&site.root), proposed);
        Self {
            site,
            adapter,
            remove,
            approval,
            switch,
        }
    }

    /// Requires that reading, repair and removal are refused and change nothing.
    fn assert_refused(&self, code: LifecycleCode) {
        let proposed = files(&self.site.root);
        let fresh = canonical::installer(&self.site, &self.adapter);
        assert_eq!(fresh.list().unwrap_err().code(), code);
        assert_eq!(fresh.repair(&Uninterrupted).unwrap_err().code(), code);
        assert_eq!(
            fresh
                .uninstall(&self.remove, &self.approval, &Uninterrupted)
                .unwrap_err()
                .code(),
            code
        );
        assert_eq!(files(&self.site.root), proposed);
    }
}
