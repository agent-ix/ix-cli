// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! A prospective receipt-history writer must pass the pinned reader checkpoint first.

use std::fs;

use ix_marketplace::lifecycle::{LifecycleCode, ReceiptAction, Uninterrupted, rollback_guard};
use ix_trace_rs::trace;
use serde_json::json;

use super::canonical;
use super::fixture::{Fixture, files};

#[test]
#[trace("FR-208-AC-5", "FR-060-AC-7", "FR-214-AC-11")]
fn history_outside_the_reader_window_cannot_be_published_or_silently_erased() {
    // Check the header and the extra field independently. A strict field
    // reader alone cannot reject an otherwise valid unsupported version.
    for (version, extended) in [(1, true), (2, false), (2, true)] {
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
        // Change only the disposable generation. The approved writer remains
        // v1. Both a disguised extension and a next-format generation must fail.
        let witness = rollback_guard(&site.root).unwrap();
        generation["version"] = json!(version);
        if extended {
            generation["activation_history"] = json!([id]);
        }
        fs::write(&file, serde_json::to_vec(&generation).unwrap()).unwrap();
        let proposed = files(&site.root);
        assert_eq!(
            witness.confirm().unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        drop(witness);
        assert_eq!(files(&site.root), proposed);
        let fresh = canonical::installer(&site, &adapter);
        assert_eq!(
            fresh.list().unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(
            fresh.repair(&Uninterrupted).unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(
            fresh
                .uninstall(&remove, &approval, &Uninterrupted)
                .unwrap_err()
                .code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(files(&site.root), proposed);
    }
}
