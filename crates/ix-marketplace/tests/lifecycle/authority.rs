// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable operator trust and grants, read by independent processes (FR-130).

use std::fs;
use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ix_marketplace::lifecycle::{
    ActivationId, ArtifactAccess, ArtifactLimits, ArtifactOrigin, ArtifactRequest, Authority,
    AuthorityListing, AuthorityRead, AuthorityStore, CanonicalAdmission, ContributionBinding,
    GrantBinding, Installer, LifecycleCause, LifecycleCode, LifecycleError, Revocation,
    TrustDecision, TrustId, Uninterrupted,
};
use ix_marketplace::{
    ArtifactDigest, ArtifactIdentity, CatalogSourceId, InstallScope, PublisherId,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::canonical::{TOOL, admission};
#[cfg(not(feature = "catalog-writer-draft"))]
use super::fixture::files;
use super::fixture::{Catalog, Fixture, in_child, operation, run_child};

const AUDIENCE: &str = "https://catalog.example";
const LIMIT: Duration = Duration::from_secs(20);

fn identity(source: &str, module: &str, digit: char) -> ArtifactIdentity {
    serde_json::from_value(json!({
        "source": source, "module": module, "version": "1.0.0", "platform": "linux/x86_64",
        "digest": digest(digit),
    }))
    .unwrap()
}

fn digest(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

fn catalog<'a>(scope: &'a InstallScope, identity: &'a ArtifactIdentity) -> ArtifactRequest<'a> {
    ArtifactRequest {
        scope,
        identity,
        origin: &ArtifactOrigin::Catalog,
    }
}

fn request<'a>(scope: &'a InstallScope, decision: &'a TrustDecision) -> ArtifactRequest<'a> {
    ArtifactRequest {
        scope,
        identity: &decision.artifact,
        origin: &decision.origin,
    }
}

fn synthetic_link(scope: &InstallScope, name: &str, digit: char) -> TrustDecision {
    TrustDecision {
        id: TrustId(0),
        project: scope.project_root().map(Path::to_owned),
        artifact: identity("local-link", name, digit),
        origin: ArtifactOrigin::Link {
            directory: scope.state_root().to_owned(),
        },
    }
}

fn authorization(
    store: &AuthorityStore,
    request: ArtifactRequest<'_>,
) -> Result<TrustId, LifecycleCode> {
    store
        .read()
        .and_then(|read| read.authorization(request))
        .map_err(|error| error.code())
}

fn granted(
    store: &AuthorityStore,
    binding: &ContributionBinding,
    command: &[String],
    name: &str,
    version: u32,
) -> Result<(String, Option<String>), LifecycleCode> {
    let mut requested = operation(name);
    requested.version = NonZeroU32::new(version).unwrap();
    store
        .read()
        .and_then(|read| read.grant(binding, command, &requested))
        .map(|grant| {
            assert_eq!(grant.operation, requested);
            (grant.audience, grant.secret)
        })
        .map_err(|error| error.code())
}

/// The grant for the root route of an installed command.
fn grant_for(binding: &ContributionBinding) -> GrantBinding {
    GrantBinding {
        project: binding.scope.project_root().map(Path::to_owned),
        module: binding.module.clone(),
        receipt: binding.receipt,
        activation: binding.activation,
        command: command(binding),
        operation: operation("read"),
        audience: AUDIENCE.to_owned(),
        secret: Some("api-key".to_owned()),
    }
}

fn command(binding: &ContributionBinding) -> Vec<String> {
    vec![binding.contribution.name.as_str().to_owned()]
}

/// Installs one version of `tool` and returns its active command binding.
fn activate(fixture: &Fixture, version: &str) -> ContributionBinding {
    let catalog = &fixture.catalog;
    let store = AuthorityStore::new(&catalog.scope);
    activate_trusted(fixture, catalog, &store, "tool", version)
}

fn record(root: &Path) -> PathBuf {
    root.join("module-lifecycle/v1/authority.json")
}

fn ids(listing: &AuthorityListing) -> Vec<u64> {
    listing.trust.iter().map(|item| item.id.0).collect()
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + LIMIT;
    while !path.exists() {
        assert!(Instant::now() < deadline, "{}", path.display());
        thread::park_timeout(Duration::from_millis(5));
    }
}

#[test]
#[trace("FR-130-AC-1")]
fn recorded_trust_covers_one_exact_artifact_in_a_new_process() {
    let fixture = Fixture::new();
    fixture.project("project");
    let store = AuthorityStore::new(&fixture.catalog.scope);
    let tool = synthetic_link(&fixture.catalog.scope, "fixture/tool", 'a');
    let request = request(&fixture.catalog.scope, &tool);
    let issued = store.trust(&[request]).unwrap();
    assert_eq!(store.trust(&[request]).unwrap(), issued);
    run_child("authority::exact_trust_child", &fixture.root);
}

#[test]
fn exact_trust_child() {
    in_child(|root, _| {
        let user = InstallScope::user(root).unwrap();
        let project = InstallScope::project(root, &root.with_file_name("project")).unwrap();
        let store = AuthorityStore::new(&user);
        let listing = store.listing().unwrap();
        let [decision] = listing.trust.as_slice() else {
            panic!("{listing:?}");
        };
        let trusted = &decision.artifact;
        assert_eq!(
            authorization(&store, request(&user, decision)),
            Ok(decision.id)
        );

        let denied = Err(LifecycleCode::TrustDenied);
        assert_eq!(authorization(&store, request(&project, decision)), denied);
        assert_eq!(authorization(&store, catalog(&user, trusted)), denied);
        let link = ArtifactOrigin::Link {
            directory: root.with_file_name("different"),
        };
        let linked = ArtifactRequest {
            origin: &link,
            ..catalog(&user, trusted)
        };
        assert_eq!(authorization(&store, linked), denied);
        for (field, value) in [
            ("source", json!("mirror")),
            ("module", json!("fixture/other")),
            ("version", json!("1.0.1")),
            ("platform", json!("macos/aarch64")),
            ("digest", json!(digest('b'))),
        ] {
            let mut other = serde_json::to_value(trusted).unwrap();
            *other.get_mut(field).unwrap() = value;
            let other = serde_json::from_value(other).unwrap();
            assert_eq!(
                authorization(
                    &store,
                    ArtifactRequest {
                        identity: &other,
                        ..request(&user, decision)
                    }
                ),
                denied,
                "{field}"
            );
        }
    });
}

#[test]
#[trace("FR-130-AC-2")]
fn revocation_covers_every_scope_and_never_reissues_an_id() {
    let mirror = Revocation::Source(CatalogSourceId::try_new("mirror").unwrap());
    let partner = Revocation::Publisher(PublisherId::try_new("partner").unwrap());
    let first = Revocation::Artifact(ArtifactDigest::try_new(&digest('a')).unwrap());
    for (selection, removed) in [
        (mirror, &[3, 5][..]),
        (partner, &[4, 5]),
        (first, &[1, 2, 3]),
    ] {
        let fixture = Fixture::new();
        let user = &fixture.catalog.scope;
        let project = fixture.project("project").scope;
        let store = AuthorityStore::new(user);
        let tool = identity("fixture", "fixture/tool", 'a');
        let mirrored = identity("mirror", "fixture/tool", 'a');
        let other = identity("fixture", "partner/tool", 'b');
        let extra = identity("mirror", "partner/extra", 'c');
        let requests = [
            catalog(user, &tool),
            catalog(&project, &tool),
            catalog(user, &mirrored),
            catalog(user, &other),
            catalog(user, &extra),
        ];
        assert_eq!(
            store.trust(&requests).unwrap_err().code(),
            LifecycleCode::RollbackIncompatible
        );
        let bootstrap = synthetic_link(user, "fixture/bootstrap", 'b');
        store.trust(&[request(user, &bootstrap)]).unwrap();
        // Model extant v1 catalog decisions. Revocation stays available
        // during the window even though the writer refuses new catalog trust.
        let path = record(&fixture.root);
        let mut historical: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let trust: Vec<_> = (1..)
            .zip(requests)
            .map(|(id, request)| TrustDecision {
                id: TrustId(id),
                project: request.scope.project_root().map(Path::to_owned),
                artifact: request.identity.clone(),
                origin: request.origin.clone(),
            })
            .collect();
        historical["serial"] = json!(5);
        historical["trust"] = json!(trust);
        fs::write(&path, serde_json::to_vec(&historical).unwrap()).unwrap();

        let withdrawn = store.revoke(&selection).unwrap();
        assert_eq!(ids(&withdrawn), removed, "{selection:?}");
        let kept: Vec<_> = (1..=5).filter(|id| !removed.contains(id)).collect();
        assert_eq!(ids(&store.listing().unwrap()), kept);
        assert!(store.revoke(&selection).unwrap().is_empty());

        let revoked = &withdrawn.trust.last().unwrap().artifact;
        let mut again = synthetic_link(user, "fixture/reapproved", 'd');
        again.artifact.digest = revoked.digest.clone();
        fs::write(
            fixture.root.with_file_name("again.json"),
            serde_json::to_vec(&again).unwrap(),
        )
        .unwrap();
        run_child("authority::trust_again_child", &fixture.root);
        assert_eq!(authorization(&store, request(user, &again)), Ok(TrustId(6)));
    }
}

#[test]
fn trust_again_child() {
    in_child(|root, _| {
        let bytes = fs::read(root.with_file_name("again.json")).unwrap();
        let again: TrustDecision = serde_json::from_slice(&bytes).unwrap();
        let user = InstallScope::user(root).unwrap();
        AuthorityStore::new(&user)
            .trust(&[request(&user, &again)])
            .unwrap();
    });
}

#[test]
#[trace("FR-130-AC-3")]
fn a_grant_covers_one_exact_activation_path_and_operation_version() {
    let fixture = Fixture::new();
    let binding = activate(&fixture, "1.0.0");
    let store = AuthorityStore::new(&fixture.catalog.scope);
    let path = command(&binding);
    let denied = Err(LifecycleCode::CapabilityDenied);
    assert_eq!(granted(&store, &binding, &path, "read", 1), denied);

    let issued = store.grant(grant_for(&binding)).unwrap();
    assert_eq!(store.grant(grant_for(&binding)).unwrap(), issued);
    assert_eq!(
        granted(&store, &binding, &path, "read", 1),
        Ok((
            AUDIENCE.to_owned(),
            Some("mod-7-fixture-tool.api-key".to_owned())
        ))
    );
    let nested = [path.clone(), vec!["other".to_owned()]].concat();
    assert_eq!(granted(&store, &binding, &nested, "read", 1), denied);
    assert_eq!(granted(&store, &binding, &path, "write", 1), denied);
    assert_eq!(granted(&store, &binding, &path, "read", 2), denied);

    let later: ActivationId = activate(&fixture, "2.0.0").activation;
    assert_ne!(later, binding.activation);
    let reactivated = ContributionBinding {
        activation: later,
        ..binding.clone()
    };
    assert_eq!(granted(&store, &reactivated, &path, "read", 1), denied);

    let withdrawn = store.revoke(&Revocation::Grant(issued)).unwrap();
    assert_eq!(withdrawn.grants.len(), 1);
    assert_eq!(granted(&store, &binding, &path, "read", 1), denied);
}

#[test]
#[trace("FR-130-AC-4")]
fn an_altered_record_authorizes_nothing_and_accepts_no_change() {
    let fixture = Fixture::new();
    let binding = activate(&fixture, "1.0.0");
    let user = &fixture.catalog.scope;
    let store = AuthorityStore::new(user);
    let tool = store.listing().unwrap().trust.pop().unwrap();
    let read = |store: &AuthorityStore| {
        (
            authorization(store, request(user, &tool)),
            granted(store, &binding, &command(&binding), "read", 1).map(|_| ()),
        )
    };
    assert_eq!(
        read(&store),
        (Ok(tool.id), Err(LifecycleCode::CapabilityDenied))
    );
    let grant = store.grant(grant_for(&binding)).unwrap();
    assert_eq!(read(&store), (Ok(tool.id), Ok(())));

    let path = record(&fixture.root);
    let valid = fs::read(&path).unwrap();
    let invalid = || {
        assert_eq!(
            read(&store),
            (
                Err(LifecycleCode::StateInvalid),
                Err(LifecycleCode::StateInvalid)
            )
        );
        let before = fs::read(&path).unwrap();
        assert_eq!(
            store.trust(&[request(user, &tool)]).unwrap_err().code(),
            LifecycleCode::StateInvalid
        );
        assert_eq!(fs::read(&path).unwrap(), before);
    };
    for (pointer, field, value) in [
        ("", "unknown", json!(true)),
        ("/grants/0/binding", "unknown", json!(true)),
        ("", "version", json!(2)),
        ("/grants/0", "id", json!(tool.id)),
        ("/grants/0", "id", json!(grant.0 + 1)),
        ("/grants/0/binding", "audience", json!("")),
    ] {
        let mut document: Value = serde_json::from_slice(&valid).unwrap();
        document
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(field.to_owned(), value);
        fs::write(&path, document.to_string()).unwrap();
        invalid();
    }
    fs::write(&path, &valid).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    invalid();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read(&store), (Ok(tool.id), Ok(())));
}

#[test]
#[trace("FR-130-AC-6")]
fn a_record_authorizes_nothing_without_its_readable_lock() {
    let fixture = Fixture::new();
    let binding = activate(&fixture, "1.0.0");
    let user = &fixture.catalog.scope;
    let store = AuthorityStore::new(user);
    let tool = store.listing().unwrap().trust.pop().unwrap();
    let other = synthetic_link(user, "fixture/other", 'b');
    store.grant(grant_for(&binding)).unwrap();
    let path = record(&fixture.root);
    let lock = path.with_extension("lock");
    let valid = fs::read(&path).unwrap();
    let read = || {
        (
            authorization(&store, request(user, &tool)),
            granted(&store, &binding, &command(&binding), "read", 1).map(|_| ()),
        )
    };
    let refused = |code: LifecycleCode| {
        assert_eq!(read(), (Err(code), Err(code)));
        let addition = store.trust(&[request(user, &other)]);
        assert_eq!(addition.unwrap_err().code(), code);
        let withdrawal = store.revoke(&Revocation::Artifact(tool.artifact.digest.clone()));
        assert_eq!(withdrawal.unwrap_err().code(), code);
    };

    fs::remove_file(&lock).unwrap();
    refused(LifecycleCode::StateInvalid);
    assert!(!lock.exists());
    fs::write(&lock, "").unwrap();
    for unreadable in [&lock, &path] {
        fs::set_permissions(unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        refused(LifecycleCode::StorageUnavailable);
        fs::set_permissions(unreadable, fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(fs::read(&path).unwrap(), valid);
    assert_eq!(read(), (Ok(tool.id), Ok(())));
}

#[test]
#[trace("FR-130-AC-5", "FR-064-AC-4")]
fn a_change_waits_for_a_lease_in_another_process() {
    let fixture = Fixture::new();
    let user = &fixture.catalog.scope;
    let store = AuthorityStore::new(user);
    let tool = synthetic_link(user, "fixture/tool", 'a');
    store.trust(&[request(user, &tool)]).unwrap();
    let selection = Revocation::Artifact(tool.artifact.digest.clone());
    let (done, result) = mpsc::channel();
    thread::scope(|threads| {
        let holder = threads.spawn(|| run_child("authority::lease_child", &fixture.root));
        wait_for(&fixture.root.with_file_name("held"));
        threads.spawn(|| done.send(store.revoke(&selection)).unwrap());
        assert!(result.recv_timeout(Duration::from_millis(200)).is_err());
        fs::write(fixture.root.with_file_name("release"), "").unwrap();
        let withdrawn = result.recv_timeout(LIMIT).unwrap().unwrap();
        assert_eq!(withdrawn.trust.len(), 1);
        holder.join().unwrap();
    });
    assert_eq!(
        authorization(&store, request(user, &tool)),
        Err(LifecycleCode::TrustDenied)
    );
}

#[test]
fn lease_child() {
    in_child(|root, _| {
        let user = InstallScope::user(root).unwrap();
        let store = AuthorityStore::new(&user);
        let decision = store.listing().unwrap().trust.pop().unwrap();
        let lease = store.read().unwrap();
        fs::write(root.with_file_name("held"), "").unwrap();
        wait_for(&root.with_file_name("release"));
        assert_eq!(
            lease.authorization(request(&user, &decision)).unwrap(),
            decision.id
        );
    });
}

#[test]
#[trace("FR-130-AC-5")]
fn an_interrupted_write_keeps_the_previous_record() {
    let fixture = Fixture::new();
    let user = &fixture.catalog.scope;
    let store = AuthorityStore::new(user);
    let tool = synthetic_link(user, "fixture/tool", 'a');
    store.trust(&[request(user, &tool)]).unwrap();
    let path = record(&fixture.root);
    let before = fs::read(&path).unwrap();
    let directory = path.parent().unwrap();
    fs::write(directory.join(".tmpabandoned"), b"{\"version\":1,").unwrap();

    fs::set_permissions(directory, fs::Permissions::from_mode(0o500)).unwrap();
    let refused = store.revoke(&Revocation::Artifact(tool.artifact.digest.clone()));
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        refused.unwrap_err().code(),
        LifecycleCode::StorageUnavailable
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(authorization(&store, request(user, &tool)), Ok(TrustId(1)));
}

/// Installs and activates one module in one scope under recorded trust.
fn activate_trusted(
    fixture: &Fixture,
    catalog: &Catalog,
    store: &AuthorityStore,
    name: &str,
    version: &str,
) -> ContributionBinding {
    let adapter = admission(&[]);
    let installer = governed(fixture, catalog, &adapter, store);
    let directory = fixture.link_dir(&format!("{name}-{version}"));
    let mut manifest = TOOL
        .replace("fixture/tool", &format!("fixture/{name}"))
        .replace("root = \"tool\"", &format!("root = \"{name}\""))
        .replace("version = \"1.0.0\"", &format!("version = \"{version}\""));
    manifest.push_str("\n[[secrets]]\nname = \"api-key\"\ndescription = \"Fixture credential\"\n");
    fs::write(directory.join("ix-module.toml"), manifest).unwrap();
    let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let lock = adapter.link_lock(&catalog.scope, &link, None).unwrap();
    let plan = installer.plan(lock, true, Some(&link)).unwrap();
    store.trust(&plan.requests().collect::<Vec<_>>()).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let access = ArtifactAccess::Offline;
    installer
        .install(&plan, &approval, Some(link), access, &Uninterrupted)
        .unwrap();
    installer
        .bindings()
        .unwrap()
        .into_iter()
        .find(|binding| binding.module.name() == name)
        .unwrap()
}

/// An installer that reads its trust from the given authority.
fn governed<'a>(
    fixture: &'a Fixture,
    catalog: &'a Catalog,
    adapter: &'a CanonicalAdmission,
    authority: &'a dyn Authority,
) -> Installer<'a, CanonicalAdmission> {
    Installer::new(
        catalog.scope.clone(),
        catalog,
        authority,
        Some(adapter),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap()
}

/// Attempts one operation start and requires that a refusal starts nothing.
fn start(
    installer: &Installer<'_, CanonicalAdmission>,
    binding: &ContributionBinding,
) -> Result<(), LifecycleCode> {
    let mut started = false;
    let outcome = installer
        .authorize(binding)
        .and_then(|lease| {
            lease.start(|_| {
                started = true;
                Ok(())
            })
        })
        .map(|_| ())
        .map_err(|error| error.code());
    assert_eq!(started, outcome.is_ok());
    outcome
}

fn artifact(store: &AuthorityStore) -> Revocation {
    let decision = store.listing().unwrap().trust.pop().unwrap();
    Revocation::Artifact(decision.artifact.digest)
}

#[test]
#[trace("FR-130-AC-7")]
fn repair_restores_a_lost_lock_and_the_next_revocation_applies() {
    let fixture = Fixture::new();
    let user = &fixture.catalog;
    let store = AuthorityStore::new(&user.scope);
    let path = record(&fixture.root);
    let lock = path.with_extension("lock");
    assert!(!store.repair().unwrap());
    assert!(!path.exists() && !lock.exists());

    let binding = activate_trusted(&fixture, user, &store, "tool", "1.0.0");
    let adapter = admission(&[]);
    let installer = governed(&fixture, user, &adapter, &store);
    let valid = fs::read(&path).unwrap();
    assert!(!store.repair().unwrap());
    let selection = artifact(&store);
    let refusal = || store.repair().map_err(|error| error.code()).unwrap_err();
    fs::write(&path, b"{}").unwrap();
    assert_eq!(refusal(), LifecycleCode::StateInvalid);
    fs::write(&path, &valid).unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(refusal(), LifecycleCode::StorageUnavailable);
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();

    fs::remove_file(&lock).unwrap();
    assert_eq!(
        start(&installer, &binding),
        Err(LifecycleCode::StateInvalid)
    );
    let refused = store.revoke(&selection).unwrap_err();
    assert_eq!(refused.code(), LifecycleCode::StateInvalid);
    assert_eq!(refused.cause(), Some(LifecycleCause::AuthorityLockMissing));
    fs::write(&path, b"{}").unwrap();
    assert_eq!(refusal(), LifecycleCode::StateInvalid);
    assert!(!lock.exists());
    fs::write(&path, &valid).unwrap();

    assert!(store.repair().unwrap());
    assert_eq!(fs::read(&path).unwrap(), valid);
    assert_eq!(
        fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(start(&installer, &binding), Ok(()));
    assert_eq!(store.revoke(&selection).unwrap().trust.len(), 1);
    assert_eq!(start(&installer, &binding), Err(LifecycleCode::TrustDenied));
}

/// Damage hides neither a catalog generation in another scope nor one beside it.
#[cfg(not(feature = "catalog-writer-draft"))]
#[test]
#[trace("FR-060-AC-9", "FR-130-AC-7")]
fn repair_beside_damage_restores_no_lock_while_a_catalog_generation_is_retained() {
    let fixture = Fixture::new();
    let user = &fixture.catalog;
    let project = fixture.project("project");
    let store = AuthorityStore::new(&user.scope);
    activate_trusted(&fixture, user, &store, "tool", "1.0.0");
    activate_trusted(&fixture, &project, &store, "other", "1.0.0");
    let lifecycle = fixture.root.join("module-lifecycle/v1");
    let entries = |directory: &Path| -> Vec<PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        paths.sort();
        paths
    };
    let scopes = entries(&lifecycle.join("scopes"));
    let enrollments = entries(&lifecycle.join("enrolled"));
    assert_eq!((scopes.len(), enrollments.len()), (2, 2));
    let lock = record(&fixture.root).with_extension("lock");

    let mut damaged: Vec<_> = scopes
        .iter()
        .map(|scope| scope.join("current.json"))
        .collect();
    damaged.extend(enrollments);
    // The scan order follows a digest, so each scope takes both roles.
    for scope in &scopes {
        let pointer: Value =
            serde_json::from_slice(&fs::read(scope.join("current.json")).unwrap()).unwrap();
        let id = pointer.get("id").unwrap();
        let generation = scope.join(format!("generations/{id}.json"));
        let supported = fs::read(&generation).unwrap();
        let mut document: Value = serde_json::from_slice(&supported).unwrap();
        *document.get_mut("version").unwrap() = json!(2);
        let catalog = document.to_string();

        for path in &damaged {
            let intact = fs::read(path).unwrap();
            fs::write(path, b"{}").unwrap();
            fs::write(&generation, &catalog).unwrap();
            fs::remove_file(&lock).unwrap();
            let state = files(&fixture.root);
            assert_eq!(
                store.repair().map_err(|error| error.code()),
                Err(LifecycleCode::RollbackIncompatible),
                "{}",
                path.display()
            );
            assert_eq!(files(&fixture.root), state);

            // The same damage alone does not hold back the lock.
            fs::write(&generation, &supported).unwrap();
            assert!(store.repair().unwrap(), "{}", path.display());
            fs::write(path, intact).unwrap();
        }
    }
}

#[test]
#[trace("FR-130-AC-8")]
fn repair_waits_for_an_operation_that_is_about_to_start() {
    let fixture = Fixture::new();
    let user = &fixture.catalog;
    let store = AuthorityStore::new(&user.scope);
    let binding = activate_trusted(&fixture, user, &store, "tool", "1.0.0");
    let adapter = admission(&[]);
    let installer = governed(&fixture, user, &adapter, &store);
    let lock = record(&fixture.root).with_extension("lock");
    let selection = artifact(&store);

    let lease = installer.authorize(&binding).unwrap();
    fs::remove_file(&lock).unwrap();
    let (done, result) = mpsc::channel();
    thread::scope(|threads| {
        threads.spawn(|| done.send(store.repair()).unwrap());
        assert!(result.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(!lock.exists());
        let mut started = false;
        let outcome = lease.start(|_| {
            started = true;
            Ok(())
        });
        assert!(!started);
        assert_eq!(
            outcome.err().map(|error| error.code()),
            Some(LifecycleCode::StateInvalid)
        );
        assert!(result.recv_timeout(LIMIT).unwrap().unwrap());
    });
    store.revoke(&selection).unwrap();
    assert_eq!(start(&installer, &binding), Err(LifecycleCode::TrustDenied));
}

/// Replaces the lock and withdraws trust after each lease is taken.
struct LostAfterRead<'a>(&'a AuthorityStore, PathBuf);

impl Authority for LostAfterRead<'_> {
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>, LifecycleError> {
        let lease = self.0.read()?;
        let selection = artifact(self.0);
        fs::remove_file(&self.1).unwrap();
        assert!(self.0.repair()?);
        assert_eq!(self.0.revoke(&selection)?.trust.len(), 1);
        Ok(lease)
    }
}

#[test]
#[trace("FR-130-AC-8")]
fn a_lease_on_a_replaced_lock_authorizes_nothing() {
    let fixture = Fixture::new();
    let user = &fixture.catalog;
    let store = AuthorityStore::new(&user.scope);
    let binding = activate_trusted(&fixture, user, &store, "tool", "1.0.0");
    let lock = record(&fixture.root).with_extension("lock");
    let authority = LostAfterRead(&store, lock);
    let adapter = admission(&[]);
    let installer = governed(&fixture, user, &adapter, &authority);
    assert_eq!(
        start(&installer, &binding),
        Err(LifecycleCode::StateInvalid)
    );
}

#[test]
#[trace("FR-130-AC-9", "FR-064-AC-4")]
fn trust_after_a_lost_record_never_revives_an_activation() {
    for lock_survives in [true, false] {
        let fixture = Fixture::new();
        let store = AuthorityStore::new(&fixture.catalog.scope);
        let project = fixture.project("project");
        let user = &fixture.catalog;
        let first = activate_trusted(&fixture, user, &store, "tool", "1.0.0");
        // The highest retained authorization belongs to another scope.
        let second = activate_trusted(&fixture, &project, &store, "other", "1.0.0");
        let trusted = store.listing().unwrap();
        let highest = trusted.trust.iter().map(|item| item.id).max().unwrap();
        let path = record(&fixture.root);
        fs::remove_file(&path).unwrap();
        if !lock_survives {
            fs::remove_file(path.with_extension("lock")).unwrap();
        }

        let scopes = fixture.root.join("module-lifecycle/v1/scopes");
        let scope = fs::read_dir(scopes).unwrap().next().unwrap().unwrap();
        let generation = scope.path().join("generations/1.json");
        let valid = fs::read(&generation).unwrap();
        let again = || {
            let requests: Vec<_> = trusted
                .trust
                .iter()
                .zip([&user.scope, &project.scope])
                .map(|(item, scope)| ArtifactRequest {
                    scope,
                    identity: &item.artifact,
                    origin: &item.origin,
                })
                .collect();
            store.trust(&requests)
        };
        fs::write(&generation, b"{}").unwrap();
        assert_eq!(again().unwrap_err().code(), LifecycleCode::StateInvalid);
        assert!(!path.exists());
        fs::write(&generation, valid).unwrap();

        let issued = again().unwrap();
        assert!(issued.iter().all(|id| *id > highest), "{issued:?}");
        let adapter = admission(&[]);
        for (scope, binding) in [(user, &first), (&project, &second)] {
            let installer = governed(&fixture, scope, &adapter, &store);
            assert_eq!(start(&installer, binding), Err(LifecycleCode::TrustDenied));
        }
    }
}

#[test]
#[trace("FR-063-AC-5", "FR-063-AC-8")]
fn each_lost_scope_lock_fails_closed_or_is_created_again() {
    for name in ["root.lock", "writer.lock", "publication.lock"] {
        let fixture = Fixture::new();
        let binding = activate(&fixture, "1.0.0");
        let adapter = admission(&[]);
        let authority = AuthorityStore::new(&fixture.catalog.scope);
        let installer = governed(&fixture, &fixture.catalog, &adapter, &authority);
        let lock = if name == "root.lock" {
            fixture.root.join("module-lifecycle/v1").join(name)
        } else {
            fixture.scope_directory().join(name)
        };
        fs::remove_file(&lock).unwrap();
        // Only the gate protects a start. Writers create the other locks.
        let expected = if name == "publication.lock" {
            Err(LifecycleCode::StateInvalid)
        } else {
            Ok(())
        };
        assert_eq!(start(&installer, &binding), expected, "{name}");
        installer.repair(&Uninterrupted).unwrap();
        assert!(lock.exists(), "{name}");
        assert_eq!(start(&installer, &binding), Ok(()), "{name}");
        activate(&fixture, "2.0.0");
        assert_eq!(
            start(&installer, &binding),
            Err(LifecycleCode::ActivationStale),
            "{name}"
        );
    }
}
