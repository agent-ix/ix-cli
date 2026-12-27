// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Hold the granted route and the granted broker request up to their real effect callbacks.

use super::{
    AuthorityStore, Fixture, LifecycleCode, Revocation, admission, approved, files, governed,
};
use ix_marketplace::lifecycle::{
    ArtifactAccess, ContributionBinding, FailurePoint, GrantDecision, LifecycleControl,
    Uninterrupted,
};
use ix_trace_rs::trace;
use std::fs;
use std::path::PathBuf;

struct LoseLock(PathBuf);

impl LifecycleControl for LoseLock {
    fn checkpoint(&self, point: FailurePoint) -> std::io::Result<()> {
        if point == FailurePoint::Prepared {
            let original = self.0.with_extension("original");
            fs::rename(&self.0, &original)?;
            fs::copy(&original, &self.0)?;
        }
        Ok(())
    }
}

#[test]
#[trace("FR-063-AC-1", "FR-130-AC-8", "IT-006-SC-07")]
fn loss_of_the_authority_lock_at_the_prepared_boundary_cannot_publish_a_receipt() {
    let site = Fixture::new();
    let adapter = admission();
    let store = AuthorityStore::new(&site.catalog.scope);
    let installer = governed(&site, &adapter, &store);
    let directory = site.link_dir("new");
    fs::write(directory.join("ix-module.toml"), super::TOOL).unwrap();
    let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let lock = adapter.link_lock(&site.catalog.scope, &link, None).unwrap();
    let plan = installer.plan(lock, true, Some(&link)).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    store.trust(&plan.requests().collect::<Vec<_>>()).unwrap();
    let swapped = LoseLock(site.root.join("module-lifecycle/v1/authority.lock"));
    let failure = installer.install(
        &plan,
        &approval,
        Some(link),
        ArtifactAccess::Offline,
        &swapped,
    );
    let error = failure.unwrap_err();
    assert_eq!(error.code(), LifecycleCode::StateInvalid);
    assert!(error.committed().is_none());
    let current = governed(&site, &adapter, &store);
    assert_eq!(
        current.scope_plan().unwrap().generation(),
        plan.scope().generation()
    );
    assert!(current.list().unwrap().is_empty());
    assert_eq!(current.bindings().unwrap(), [] as [ContributionBinding; 0]);
}

#[test]
#[trace("FR-130-AC-8", "FR-064-AC-5", "IT-006-SC-07")]
fn swapping_the_lock_after_admission_refuses_both_ready_effects() {
    for replace_policy in [false, true] {
        let site = Fixture::new();
        let adapter = admission();
        let authority = AuthorityStore::new(&site.catalog.scope);
        let grant = approved(&site, &adapter, &authority);
        let installer = governed(&site, &adapter, &authority);
        let binding = installer.bindings().unwrap().pop().unwrap();
        let command = installer.authorize(&binding).unwrap();
        let (broker, _) = installer
            .authorize_broker(&binding, &grant.command, &grant.operation)
            .unwrap();
        let lock = if replace_policy {
            site.root.join("module-lifecycle/v1/authority.lock")
        } else {
            site.scope_directory().join("publication.lock")
        };
        let displaced = site.root.join("original.lock");
        fs::rename(&lock, &displaced).unwrap();
        fs::copy(&displaced, &lock).unwrap();
        let prior = files(&site.root);
        let mut effects = Vec::new();
        for (name, lease) in [("command", command), ("credential", broker)] {
            let result = lease.start(|_| {
                effects.push(name);
                Ok(())
            });
            assert_eq!(
                result.err().map(|error| error.code()),
                Some(LifecycleCode::StateInvalid),
                "{lock:?} {name}"
            );
        }
        assert_eq!(effects, [] as [&str; 0]);
        assert_eq!(files(&site.root), prior);
    }
}

#[test]
#[trace("FR-064-AC-4", "FR-130-AC-4", "IT-006-SC-07")]
fn replacing_a_revoked_record_under_an_unchanged_lock_invalidates_an_already_admitted_start() {
    let site = Fixture::new();
    let adapter = admission();
    let store = AuthorityStore::new(&site.catalog.scope);
    let grant = approved(&site, &adapter, &store);
    let installer = governed(&site, &adapter, &store);
    let binding = installer.bindings().unwrap().pop().unwrap();
    let path = site.root.join("module-lifecycle/v1/authority.json");
    let decision = store.listing().unwrap().trust.pop().unwrap();
    let prior = fs::read(&path).unwrap();
    store
        .revoke(&Revocation::Artifact(decision.artifact.digest))
        .unwrap();
    let withdrawn = fs::read(&path).unwrap();
    let refused = installer.authorize(&binding);
    assert_eq!(refused.err().unwrap().code(), LifecycleCode::TrustDenied);

    // An intact v1 backup has no independent freshness witness at process
    // startup. A live lease, however, can observe a different current record
    // before starting an operation and must refuse even under the same lock.
    fs::write(&path, prior).unwrap();
    let pending = installer.authorize(&binding).unwrap();
    let (broker, _) = installer
        .authorize_broker(&binding, &grant.command, &grant.operation)
        .unwrap();
    fs::write(&path, &withdrawn).unwrap();
    let mut dispatched = 0;
    for lease in [pending, broker] {
        let result = lease.start(|_| {
            dispatched += 1;
            Ok(())
        });
        assert_eq!(
            result.err().map(|error| error.code()),
            Some(LifecycleCode::StateInvalid)
        );
    }
    assert_eq!(dispatched, 0);
    assert_eq!(fs::read(&path).unwrap(), withdrawn);
}

#[test]
#[trace("FR-060-AC-7", "FR-214-AC-11")]
fn a_preflight_observing_revocation_cannot_certify_a_restored_older_authority() {
    use ix_marketplace::lifecycle::rollback_guard;

    let site = Fixture::new();
    let adapter = admission();
    let store = AuthorityStore::new(&site.catalog.scope);
    approved(&site, &adapter, &store);
    let path = site.root.join("module-lifecycle/v1/authority.json");
    let saved = fs::read(&path).unwrap();
    let id = store.listing().unwrap().grants.pop().unwrap().id;
    store.revoke(&Revocation::Grant(id)).unwrap();
    let withdrawn = fs::read(&path).unwrap();
    let checkpoint = rollback_guard(&site.root).unwrap();
    fs::write(&path, &saved).unwrap();
    let protected = files(&site.root);
    assert_eq!(
        checkpoint.confirm().unwrap_err().code(),
        LifecycleCode::RollbackIncompatible
    );
    assert_eq!(files(&site.root), protected);
    // Only an intact, witnessed record is eligible for the handoff.
    fs::write(&path, &withdrawn).unwrap();
    checkpoint.confirm().unwrap();
    assert_eq!(store.listing().unwrap().grants, [] as [GrantDecision; 0]);
}
