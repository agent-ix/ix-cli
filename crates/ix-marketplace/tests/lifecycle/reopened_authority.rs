// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! V1 authority proof from a real locally linked command and its own approved grant.
//! No catalog release or synthetic authority can authorize this fixture.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use ix_marketplace::TargetPlatform;
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, Authority, AuthorityStore, CanonicalAdmission, GrantBinding,
    Installer, LifecycleCode, Revocation, Uninterrupted,
};
use ix_trace_rs::trace;
use semver::Version;

use super::fixture::{Fixture, files, operation};

#[path = "last_effect.rs"]
mod last_effect;

const TOOL: &str = r#"
manifest_version = 1
id = "fixture/tool"
version = "1.0.0"
[compatibility]
host = "^1.0"
protocols = [1]
platforms = ["linux/x86_64"]
[[commands]]
root = "probe"
[[commands.routes]]
path = []
help = "Local permission probe"
executable = { entrypoint = "bin/run", mode = "structured" }
"#;

fn admission() -> CanonicalAdmission {
    CanonicalAdmission::new(
        Version::new(1, 2, 0),
        TargetPlatform::try_new("linux/x86_64").unwrap(),
        BTreeSet::default(),
    )
}

fn governed<'a>(
    site: &'a Fixture,
    adapter: &'a CanonicalAdmission,
    authority: &'a AuthorityStore,
) -> Installer<'a, CanonicalAdmission> {
    Installer::new(
        site.catalog.scope.clone(),
        &site.catalog,
        authority,
        Some(adapter),
        &site.reservations,
        ArtifactLimits::default(),
    )
    .unwrap()
}

fn approved(
    site: &Fixture,
    adapter: &CanonicalAdmission,
    authority: &AuthorityStore,
) -> GrantBinding {
    let installer = governed(site, adapter, authority);
    let root = site.link_dir("approved");
    fs::write(root.join("ix-module.toml"), TOOL).unwrap();
    let candidate = installer.capture_link(&root, &Uninterrupted).unwrap();
    let lock = adapter
        .link_lock(&site.catalog.scope, &candidate, None)
        .unwrap();
    let plan = installer.plan(lock, true, Some(&candidate)).unwrap();
    authority
        .trust(&plan.requests().collect::<Vec<_>>())
        .unwrap();
    installer
        .install(
            &plan,
            &plan.authorize(|_| true).unwrap(),
            Some(candidate),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    let current = installer.bindings().unwrap().pop().unwrap();
    let grant = GrantBinding {
        project: None,
        module: current.module,
        receipt: current.receipt,
        activation: current.activation,
        command: vec!["probe".to_owned()],
        operation: operation("fixture.lookup"),
        audience: "https://fixture.invalid".to_owned(),
        secret: None,
    };
    authority.grant(grant.clone()).unwrap();
    grant
}

#[test]
#[trace("FR-064-AC-6", "FR-130-AC-4")]
fn a_live_grant_cannot_survive_a_record_replacement_under_the_same_lock() {
    let site = Fixture::new();
    let adapter = admission();
    let authority = AuthorityStore::new(&site.catalog.scope);
    let grant = approved(&site, &adapter, &authority);
    let installer = governed(&site, &adapter, &authority);
    let binding = installer.bindings().unwrap().pop().unwrap();
    let path = site.root.join("module-lifecycle/v1/authority.json");
    let accepted = fs::read(&path).unwrap();
    let id = authority.listing().unwrap().grants.pop().unwrap().id;
    authority.revoke(&Revocation::Grant(id)).unwrap();
    let revoked = fs::read(&path).unwrap();
    let lease = authority.read().unwrap();
    assert_eq!(
        lease
            .grant(&binding, &grant.command, &grant.operation)
            .unwrap_err()
            .code(),
        LifecycleCode::CapabilityDenied
    );
    // Replace only the record, retaining the very same lock inode and current manifest.
    fs::write(&path, accepted).unwrap();
    let restored = authority.read().unwrap();
    assert!(
        restored
            .grant(&binding, &grant.command, &grant.operation)
            .is_ok()
    );
    fs::write(&path, &revoked).unwrap();
    let before = files(&site.root);
    assert_eq!(
        restored
            .grant(&binding, &grant.command, &grant.operation)
            .unwrap_err()
            .code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(files(&site.root), before);
}

#[test]
#[trace("FR-130-AC-7", "FR-130-AC-8", "IT-006-SC-07")]
fn a_replaced_lock_stops_dispatch_and_broker_before_the_next_start() {
    let site = Fixture::new();
    let adapter = admission();
    let authority = AuthorityStore::new(&site.catalog.scope);
    let grant = approved(&site, &adapter, &authority);
    let installer = governed(&site, &adapter, &authority);
    let binding = installer.bindings().unwrap().pop().unwrap();
    let lease = authority.read().unwrap();
    let decision = authority.listing().unwrap().trust.pop().unwrap();
    let request = ix_marketplace::lifecycle::ArtifactRequest {
        scope: &site.catalog.scope,
        identity: &decision.artifact,
        origin: &decision.origin,
    };
    let lock = site.root.join("module-lifecycle/v1/authority.lock");
    let replacement = site.root.join("incoming");
    fs::write(&replacement, fs::read(&lock).unwrap()).unwrap();
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(replacement, &lock).unwrap();
    assert_eq!(
        lease.authorization(request).unwrap_err().code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(
        lease
            .grant(&binding, &grant.command, &grant.operation)
            .unwrap_err()
            .code(),
        LifecycleCode::StateInvalid
    );
    drop(lease);
    authority
        .revoke(&Revocation::Artifact(decision.artifact.digest.clone()))
        .unwrap();
    let mut starts = 0;
    let outcome = installer.authorize(&binding).and_then(|lease| {
        lease.start(|_| {
            starts += 1;
            Ok(())
        })
    });
    assert_eq!(outcome.err().unwrap().code(), LifecycleCode::TrustDenied);
    assert_eq!(starts, 0);
    let broker = installer.authorize_broker(&binding, &grant.command, &grant.operation);
    assert_eq!(broker.err().unwrap().code(), LifecycleCode::TrustDenied);
}
