// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Generations that another writer altered while a change or a switch was prepared.

use std::fs;

use ix_marketplace::lifecycle::{
    CanonicalAdmission, LifecycleCode, ReceiptAction, ReceiptApproval, ReceiptPlan, Uninterrupted,
    switch_guard,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::canonical;
use super::fixture::{Fixture, files};

#[test]
#[trace("FR-208-AC-5", "FR-060-AC-4", "FR-214-AC-11")]
fn history_that_breaks_a_rule_of_its_version_is_refused_and_kept() {
    type Alter = Box<dyn Fn(&mut Value, &Value)>;
    let set = |history: fn(&Value, &Value) -> Value| -> Alter {
        Box::new(move |generation, active| {
            // A second receipt of the same scope that no activation selects.
            let mut inactive = generation["receipts"][0].clone();
            inactive["id"]["index"] = json!(1);
            let id = inactive["id"].clone();
            generation["receipts"]
                .as_array_mut()
                .unwrap()
                .push(inactive);
            generation["history"] = history(active, &id);
        })
    };
    let cases: Vec<(&str, Alter)> = vec![
        (
            "version 1 with a history",
            Box::new(|generation, _| generation["version"] = json!(1)),
        ),
        (
            "an unsupported version",
            Box::new(|generation, _| generation["version"] = json!(3)),
        ),
        (
            "no history",
            Box::new(|generation, _| {
                generation.as_object_mut().unwrap().remove("history");
            }),
        ),
        ("a null history", set(|_, _| Value::Null)),
        ("a missing list", set(|_, _| json!({"superseded": []}))),
        (
            "an unknown list",
            set(|_, _| json!({"superseded": [], "unrecorded": [], "extra": []})),
        ),
        (
            "an active receipt",
            set(|active, _| json!({"superseded": [active], "unrecorded": []})),
        ),
        (
            "a repeated receipt",
            set(|_, id| json!({"superseded": [id, id], "unrecorded": []})),
        ),
        (
            "a receipt in both lists",
            set(|_, id| json!({"superseded": [id], "unrecorded": [id]})),
        ),
        (
            "a missing receipt",
            set(|_, id| {
                let mut missing = id.clone();
                missing["index"] = json!(2);
                json!({"superseded": [], "unrecorded": [missing]})
            }),
        ),
    ];
    for (case, alter) in cases {
        let history = AlteredHistory::new(&*alter);
        assert_eq!(history.switch, LifecycleCode::StateInvalid, "{case}");
        history.assert_refused(LifecycleCode::StateInvalid);
    }
    // The same added receipt with a valid history is accepted.
    let valid = AlteredHistory::new(&*set(|_, id| json!({"superseded": [id], "unrecorded": []})));
    assert_eq!(valid.switch, LifecycleCode::ScopeChanged);
}

/// A valid change by another writer invalidates the observation, not the state.
#[test]
#[trace("FR-060-AC-9", "FR-214-AC-11")]
fn a_concurrent_format_change_ends_a_prepared_switch_and_keeps_the_scope_usable() {
    let history = AlteredHistory::new(&|generation, _| super::history::to_version_one(generation));
    assert_eq!(history.switch, LifecycleCode::ScopeChanged);
    let fresh = canonical::installer(&history.site, &history.adapter);
    assert_eq!(fresh.list().unwrap().len(), 1);
    fresh.repair(&Uninterrupted).unwrap();
    fresh
        .uninstall(&history.remove, &history.approval, &Uninterrupted)
        .unwrap();
    assert!(fresh.list().unwrap().is_empty());
    switch_guard(&history.site.root).unwrap().confirm().unwrap();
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
    /// Applies `alter` to the generation and the ID of its active receipt.
    fn new(alter: &dyn Fn(&mut Value, &Value)) -> Self {
        let site = Fixture::new();
        canonical::native_link(&site);
        let scope = site.scope_directory();
        let pointer: Value =
            serde_json::from_slice(&fs::read(scope.join("current.json")).unwrap()).unwrap();
        let file = scope
            .join("generations")
            .join(format!("{}.json", pointer["id"]));
        let mut generation: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let adapter = canonical::admission(&[]);
        let installer = canonical::installer(&site, &adapter);
        let id = installer.list().unwrap().pop().unwrap().receipt;
        let remove = installer
            .receipt_plan(ReceiptAction::Uninstall, &[id])
            .unwrap();
        let approval = remove.authorize(|_| true).unwrap();
        drop(installer);
        // Change only the disposable generation.
        let witness = switch_guard(&site.root).unwrap();
        alter(&mut generation, &json!(id));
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
