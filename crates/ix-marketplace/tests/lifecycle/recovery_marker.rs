// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;

use ix_marketplace::lifecycle::{
    ArtifactAccess, CommitPhase, FailurePoint, LifecycleCode, ModuleLifecycleEvent, ModuleReport,
    Uninterrupted,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::fixture::{Fault, Fixture, Package, files};

#[test]
#[trace("FR-063-AC-3", "FR-063-AC-8", "FR-207-AC-2")]
fn repair_refuses_invalid_intent_without_touching_the_reference_or_publishing_an_effect() {
    let site = Fixture::new();
    let installer = site.installer();
    let directory = site.link_dir("tool");
    let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let plan = installer
        .plan(
            site.lock(&[&Package::linked(link.digest())]),
            true,
            Some(&link),
        )
        .unwrap();
    let failure = installer
        .install(
            &plan,
            &plan.authorize(|_| true).unwrap(),
            Some(link),
            ArtifactAccess::Offline,
            &Fault(FailurePoint::ReferenceSync),
        )
        .unwrap_err();
    assert_eq!(failure.code(), LifecycleCode::PublicationUncertain);

    let scope = site.scope_directory();
    let marker = scope.join("intent.json");
    let pointer = scope.join("current.json");
    let reference = fs::read(&pointer).unwrap();
    let original = fs::read(&marker).unwrap();
    let valid: Value = serde_json::from_slice(&original).unwrap();
    let reopened = site.installer();
    for (field, value) in [
        ("/version", json!(2)),
        ("/scope/project", json!(site.root.join("different-project"))),
        ("/predecessor", valid["successor"].clone()),
        ("/successor", json!(u64::MAX)),
    ] {
        let mut intent = valid.clone();
        *intent.pointer_mut(field).unwrap() = value;
        fs::write(&marker, serde_json::to_vec(&intent).unwrap()).unwrap();
        let before = files(&site.root);
        let mut events = Vec::new();
        let error = reopened
            .observed(&mut |event| events.push(event))
            .repair(&Uninterrupted)
            .unwrap_err();
        assert_eq!(error.code(), LifecycleCode::StateInvalid, "{field}");
        assert!(
            matches!(
                events.as_slice(),
                [ModuleLifecycleEvent::Finished(ModuleReport::Failed {
                    code: LifecycleCode::StateInvalid,
                    committed: None,
                })]
            ),
            "{field}: {events:?}"
        );
        assert_eq!(files(&site.root), before, "{field}");
        assert_eq!(
            reopened.list().unwrap_err().code(),
            LifecycleCode::PublicationUncertain
        );
    }

    fs::write(&marker, original).unwrap();
    let repaired = reopened.repair(&Uninterrupted).unwrap();
    assert_eq!(repaired.phase, CommitPhase::Repaired);
    assert_eq!(repaired.receipts.len(), 1);
    assert_eq!(fs::read(pointer).unwrap(), reference);
    assert!(!marker.exists());
    let rows = reopened.list().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].receipt, repaired.receipts[0]);
    assert!(rows[0].activation.is_none());
}
