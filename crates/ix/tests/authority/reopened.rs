// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable authority v1 through the real linked CLI, grant reader and module child.
//!
//! The operator-approved fixture comes from the local manifest and built example in
//! `tests/authority.rs`. Corrupt fixtures alter one member of that generated file.
//! Historical JSON is a discarded, synthetic operator decision in the same root.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use ix_marketplace::InstallScope;
use ix_marketplace::lifecycle::{
    ArtifactRequest, Authority, AuthorityRead, AuthorityStore, ContributionBinding, GrantBinding,
    LifecycleCause, LifecycleCode, Revocation,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::approval::answer;
use super::{DEMO, GRANT, Site, executable, last_kind, manifest};

const LAUNCH: &[&str] = &["demo", "export", "exit", "7"];

fn linked() -> Site {
    let site = Site::new();
    let directory = site.path("source");
    fs::create_dir_all(directory.join("bin")).unwrap();
    fs::hard_link(executable(), directory.join("bin/demo")).unwrap();
    fs::write(directory.join("ix-module.toml"), manifest(DEMO, "demo")).unwrap();
    site.approve(&["link", directory.to_str().unwrap()]);
    assert_eq!(site.run(LAUNCH).status.code(), Some(7));
    site.unapproved(GRANT, "module_grant_plan");
    assert!(site.authority()["grants"].as_array().unwrap().is_empty());
    assert!(!answer(site.command(GRANT), "n").status.success());
    site.approve(GRANT);
    site
}

fn active(site: &Site) -> (AuthorityStore, ContributionBinding, GrantBinding) {
    let scope = InstallScope::user(&site.state()).unwrap();
    let store = AuthorityStore::new(&scope);
    let grant = store.listing().unwrap().grants.pop().unwrap().binding;
    let binding = ContributionBinding {
        scope,
        module: grant.module.clone(),
        receipt: grant.receipt,
        activation: grant.activation,
        contribution: serde_json::from_value(json!({"kind":"command","name":"demo"})).unwrap(),
    };
    (store, binding, grant)
}

fn denied(
    read: &dyn AuthorityRead,
    binding: &ContributionBinding,
    grant: &GrantBinding,
) -> LifecycleCode {
    read.grant(binding, &grant.command, &grant.operation)
        .unwrap_err()
        .code()
}

#[test]
#[trace("FR-060-AC-4", "FR-130-AC-4", "FR-130-AC-6", "FR-133-AC-4")]
fn incompatible_authority_stops_host_and_broker_before_work() {
    let site = linked();
    let (store, binding, grant) = active(&site);
    let path = site.record();
    let original = fs::read(&path).unwrap();
    assert!(
        store
            .read()
            .unwrap()
            .grant(&binding, &grant.command, &grant.operation)
            .is_ok()
    );
    for (parent, name, replacement) in [
        ("", "version", None),
        ("", "version", Some(json!(99))),
        ("/grants/0/binding/operation", "version", None),
        ("/grants/0/binding/operation", "version", Some(json!(0))),
        ("/grants/0/binding", "unknown", Some(json!(true))),
    ] {
        let mut row: Value = serde_json::from_slice(&original).unwrap();
        let fields = row.pointer_mut(parent).unwrap().as_object_mut().unwrap();
        if let Some(value) = replacement {
            fields.insert(name.to_owned(), value);
        } else {
            assert!(fields.remove(name).is_some());
        }
        let damaged = serde_json::to_vec(&row).unwrap();
        fs::write(&path, &damaged).unwrap();
        assert_eq!(
            store.read().err().unwrap().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(
            store.grant(grant.clone()).unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(last_kind(&site.refused(LAUNCH)), Some("state_invalid"));
        assert_eq!(last_kind(&site.refused(GRANT)), Some("state_invalid"));
        assert_eq!(fs::read(&path).unwrap(), damaged);
    }
    fs::remove_file(&path).unwrap();
    assert_eq!(
        denied(store.read().unwrap().as_ref(), &binding, &grant),
        LifecycleCode::CapabilityDenied
    );
    assert_eq!(last_kind(&site.refused(LAUNCH)), Some("trust_denied"));
    assert!(!path.exists());
}

#[test]
#[trace("FR-130-AC-7", "FR-130-AC-8", "FR-064-AC-6", "IT-006-SC-07")]
fn a_substituted_lock_never_carries_an_earlier_live_lease_across_repair() {
    let site = linked();
    let (store, binding, grant) = active(&site);
    let record = site.record();
    let lock = record.with_extension("lock");
    let old = store.read().unwrap();
    let original = fs::read(&record).unwrap();
    let substitute = site.path("substitute");
    fs::write(&substitute, fs::read(&lock).unwrap()).unwrap();
    fs::set_permissions(&substitute, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&substitute, &lock).unwrap();
    assert_eq!(
        denied(old.as_ref(), &binding, &grant),
        LifecycleCode::StateInvalid
    );
    drop(old);
    fs::remove_file(&lock).unwrap();
    let damaged = store.read().err().unwrap();
    assert_eq!(damaged.code(), LifecycleCode::StateInvalid);
    assert_eq!(damaged.cause(), Some(LifecycleCause::AuthorityLockMissing));
    assert_eq!(last_kind(&site.refused(LAUNCH)), Some("state_invalid"));
    assert_eq!(fs::read(&record).unwrap(), original);
    assert!(site.run(&["modules", "repair"]).status.success());
    assert_eq!(fs::read(&record).unwrap(), original);
    let withdrawn = store.listing().unwrap().grants.pop().unwrap();
    site.approve(&["modules", "revoke", "--grant", &withdrawn.id.0.to_string()]);
    assert_eq!(
        denied(store.read().unwrap().as_ref(), &binding, &grant),
        LifecycleCode::CapabilityDenied
    );
    assert_eq!(site.run(LAUNCH).status.code(), Some(7));
}

#[test]
#[trace("FR-130-AC-9", "FR-064-AC-4", "IT-006-SC-07")]
fn reapproving_the_exact_link_after_record_loss_cannot_restore_the_old_dispatch_or_grant() {
    let site = linked();
    let (store, binding, grant) = active(&site);
    let decision = store.listing().unwrap().trust.pop().unwrap();
    store
        .revoke(&Revocation::Artifact(decision.artifact.digest.clone()))
        .unwrap();
    assert_eq!(last_kind(&site.refused(LAUNCH)), Some("trust_denied"));
    fs::remove_file(site.record()).unwrap();
    let ids = store
        .trust(&[ArtifactRequest {
            scope: &binding.scope,
            identity: &decision.artifact,
            origin: &decision.origin,
        }])
        .unwrap();
    assert!(ids.first().is_some_and(|new| *new > decision.id));
    assert_eq!(last_kind(&site.refused(LAUNCH)), Some("trust_denied"));
    assert_eq!(
        denied(store.read().unwrap().as_ref(), &binding, &grant),
        LifecycleCode::CapabilityDenied
    );
}

#[test]
#[trace("FR-064-AC-6", "FR-130-AC-4")]
fn replacing_just_the_decisions_under_the_same_lock_invalidates_a_pending_grant() {
    let site = linked();
    let (store, binding, grant) = active(&site);
    let accepted = fs::read(site.record()).unwrap();
    let id = store.listing().unwrap().grants.pop().unwrap().id;
    store.revoke(&Revocation::Grant(id)).unwrap();
    let revoked = fs::read(site.record()).unwrap();
    assert_ne!(revoked, accepted);
    // Restore the observed fixture and acquire a lease before the replacement.
    fs::write(site.record(), accepted).unwrap();
    let held = store.read().unwrap();
    assert!(
        held.grant(&binding, &grant.command, &grant.operation)
            .is_ok()
    );
    fs::write(site.record(), revoked).unwrap();
    assert_eq!(
        denied(held.as_ref(), &binding, &grant),
        LifecycleCode::StateInvalid
    );
    drop(held);
    let reopened = store.read().unwrap();
    assert_eq!(
        denied(reopened.as_ref(), &binding, &grant),
        LifecycleCode::CapabilityDenied
    );
}
