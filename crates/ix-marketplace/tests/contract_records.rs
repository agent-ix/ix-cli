// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Refusals at the persisted V1 readers, starting from real operator records.

#![cfg(unix)]
#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(dead_code, reason = "this target only uses the V1 record producers")]
mod fixture;

use std::fs;

use fixture::{Fixture, Manifest, Package, files};
use ix_marketplace::lifecycle::{
    ArtifactAccess, AuthorityStore, LifecycleCode, Uninterrupted, rollback_guard,
};
use ix_marketplace::{CatalogErrorCode, CatalogIndex, CatalogSources, ResolutionLock};
use ix_trace_rs::trace;
use serde_json::{Value, json};

fn object(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
#[trace("FR-086-AC-2", "FR-060-AC-8", "FR-064-AC-1")]
fn the_receipt_reader_and_the_scoped_lock_reader_refuse_the_same_invalid_closure() {
    let site = Fixture::new();
    let installer = site.installer();
    let candidate = installer
        .capture_link(&site.link_dir("linked"), &Uninterrupted)
        .unwrap();
    let lock = site.lock(&[&Package::linked(candidate.digest())]);
    let plan = installer.plan(lock, true, Some(&candidate)).unwrap();
    installer
        .install(
            &plan,
            &plan.authorize(|_| true).unwrap(),
            Some(candidate),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    let binding = installer.bindings().unwrap().pop().unwrap();
    let directory = site.scope_directory();
    let pointer = object(&fs::read(directory.join("current.json")).unwrap());
    let path = directory
        .join("generations")
        .join(format!("{}.json", pointer["id"]));
    let bytes = fs::read(&path).unwrap();
    let good = object(&bytes);
    let scope = &site.catalog.scope;
    let lock = good.pointer("/receipts/0/lock").unwrap().to_string();
    let decoded = ResolutionLock::decode(lock.as_bytes(), scope).unwrap();
    assert_eq!(decoded.encode().unwrap(), plan.lock().encode().unwrap());
    for (pointer, value) in [
        ("/schema_version", json!(2)),
        ("/artifacts/0/artifact/digest", json!("sha256:00")),
        (
            "/artifacts/0/contributions/0/key/kind",
            json!("unknown_kind"),
        ),
        (
            "/artifacts/0/contributions/0/members",
            json!([{"module":"fixture/absent","kind":"command","name":"other"}]),
        ),
    ] {
        let mut generation = good.clone();
        let stored = generation.pointer_mut("/receipts/0/lock").unwrap();
        *stored.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            ResolutionLock::decode(stored.to_string().as_bytes(), scope)
                .unwrap_err()
                .code(),
            CatalogErrorCode::ResolutionLockInvalid,
            "{pointer}"
        );
        fs::write(&path, generation.to_string()).unwrap();
        let before = files(&site.root);
        assert_eq!(
            installer.list().unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(
            installer.authorize(&binding).err().unwrap().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(files(&site.root), before);
    }
    let raw = String::from_utf8(bytes.clone()).unwrap();
    let repeated = raw.replacen("\"seal\":", "\"seal\":null,\"seal\":", 1);
    assert_ne!(repeated, raw);
    fs::write(&path, &repeated).unwrap();
    assert_eq!(
        installer.bindings().unwrap_err().code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), repeated);
    fs::write(&path, bytes).unwrap();
    assert!(installer.authorize(&binding).is_ok());
}

#[test]
#[trace("FR-130-AC-4")]
fn malformed_link_decisions_cannot_be_renewed_in_place() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let candidate = installer
        .capture_link(&fixture.link_dir("approved"), &Uninterrupted)
        .unwrap();
    let plan = installer
        .plan(
            fixture.lock(&[&Package::linked(candidate.digest())]),
            true,
            Some(&candidate),
        )
        .unwrap();
    let requests = plan.requests().collect::<Vec<_>>();
    let store = AuthorityStore::new(&fixture.catalog.scope);
    let issued = store.trust(&requests).unwrap();
    assert_eq!(issued.len(), 1);
    let path = fixture.root.join("module-lifecycle/v1/authority.json");
    let bytes = fs::read(&path).unwrap();
    for (pointer, value) in [
        ("/version", json!(2)),
        ("/serial", json!(0)),
        ("/trust/0/id", json!(0)),
        ("/trust/0/artifact/digest", json!("sha256:wrong")),
        ("/trust/0/origin", json!({"kind":"link","directory":null})),
    ] {
        let mut record = object(&bytes);
        *record.pointer_mut(pointer).unwrap() = value;
        fs::write(&path, record.to_string()).unwrap();
        let before = files(&fixture.root);
        assert_eq!(
            store.listing().unwrap_err().code(),
            LifecycleCode::StateInvalid,
            "{pointer}"
        );
        assert_eq!(
            store.trust(&requests).unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(files(&fixture.root), before);
    }
    fs::write(path, bytes).unwrap();
    assert_eq!(store.listing().unwrap().trust[0].id, issued[0]);
}

#[test]
#[trace("FR-072-AC-2", "FR-072-AC-4", "FR-084-AC-2")]
fn catalog_source_release_and_contribution_readers_refuse_ambiguous_evidence() {
    let fixture = Fixture::new();
    fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let index = fs::read(&fixture.catalog.index).unwrap();
    assert!(CatalogIndex::decode(&index).is_ok());
    for (pointer, value) in [
        ("/schema_version", json!(2)),
        ("/entries/0/contributions", json!(["command", "command"])),
        ("/entries/0/release/artifacts", json!([])),
        (
            "/entries/0/release/contributions/0/key/kind",
            json!("future"),
        ),
        (
            "/entries/0/release/contributions/0/members",
            json!([{"module":"fixture/x","kind":"command","name":"x"}]),
        ),
    ] {
        let mut invalid = object(&index);
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            CatalogIndex::decode(invalid.to_string().as_bytes())
                .unwrap_err()
                .code(),
            CatalogErrorCode::IndexInvalid,
            "{pointer}"
        );
    }
    let root = fixture.root.join("marketplace");
    let registry = CatalogSources::new(&root);
    let registered = fixture.catalog.source.clone();
    registry.add(registered.clone()).unwrap();
    let record = root.join("sources.json");
    let original = fs::read(&record).unwrap();
    for document in [
        json!({"version":2,"sources":[registered]}),
        json!({"version":1,"sources":[registered,registered]}),
        json!({"version":1,"sources":[registered],"unrecognized":true}),
    ] {
        fs::write(&record, document.to_string()).unwrap();
        let before = files(&fixture.root);
        assert_eq!(
            registry.list().unwrap_err().code(),
            CatalogErrorCode::RegistryInvalid
        );
        assert_eq!(files(&fixture.root), before);
    }
    fs::write(record, original).unwrap();
    assert_eq!(registry.list().unwrap(), [registered]);
}

#[test]
#[trace("FR-060-AC-6", "FR-214-AC-5")]
fn malformed_withdrawal_history_refuses_a_switch_without_rewriting_it() {
    let site = Fixture::new();
    let state = site.root.join("marketplace");
    fs::create_dir(&state).unwrap();
    let ledger = state.join(format!("withdrawals-{}.json", "03".repeat(32)));
    fs::write(&ledger, b"[]").unwrap();
    drop(rollback_guard(&site.root).unwrap());
    let decision = json!({
        "module":"fixture/tool","version":"1.0.0","digests":[format!("sha256:{}","1".repeat(64))],
        "status":"blocked","reason":"withdrawn","revision":1
    });
    fs::write(&ledger, json!([decision]).to_string()).unwrap();
    assert_eq!(
        rollback_guard(&site.root).unwrap_err().code(),
        LifecycleCode::RollbackIncompatible
    );
    for (field, value) in [
        ("revision", json!(0)),
        ("status", json!("unknown")),
        ("digests", json!(["sha256:00"])),
        ("extra", json!(true)),
    ] {
        let mut damaged = decision.clone();
        damaged[field] = value;
        fs::write(&ledger, json!([damaged]).to_string()).unwrap();
        let original = files(&site.root);
        assert_eq!(
            rollback_guard(&site.root).unwrap_err().code(),
            LifecycleCode::StateInvalid,
            "{field}"
        );
        assert_eq!(files(&site.root), original);
    }
}
