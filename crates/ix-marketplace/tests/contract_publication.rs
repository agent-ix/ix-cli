// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cached discovery, exact approval and activation publication during the rollback window.

#![cfg(unix)]
#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(
    dead_code,
    reason = "this target exercises the link and read-only artifact paths"
)]
mod fixture;

use std::cell::Cell;
use std::fs;
use std::io;
use std::path::Path;

use fixture::{ENTRYPOINT, Fixture, Manifest, Package, STARTED, files};
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, ArtifactProvider, AuthorityStore, CatalogArtifacts,
    CommitPhase, ContributionBinding, FailurePoint, InstallPlan, Installer, LifecycleCode,
    LifecycleControl, LifecycleError, LinkCandidate, Publication, Uninterrupted,
};
use ix_marketplace::{
    CatalogCache, CatalogError, CatalogFetcher, CatalogSource, Marketplace, MetadataOrigin,
    ModuleName, ModuleRequest, PackageFetcher, PackageLocation, PackageRelease, ResolutionRequest,
    SearchMode, SearchRequest, TargetPlatform,
};
use ix_trace_rs::trace;
use serde_json::json;

struct Index(Vec<u8>);

impl CatalogFetcher for Index {
    fn fetch(&self, _: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        Ok(self.0.clone())
    }
}

struct Disconnected;

impl CatalogFetcher for Disconnected {
    fn fetch(&self, _: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        panic!("offline metadata reached the network")
    }
}

impl PackageFetcher for Disconnected {
    fn fetch_package(
        &self,
        _: &CatalogSource,
        _: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        panic!("offline artifact reached the network")
    }

    fn fetch_release_asset(
        &self,
        _: &PackageRelease,
        _: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        panic!("offline artifact reached the network")
    }
}

fn remote_source() -> CatalogSource {
    serde_json::from_value(json!({
        "id":"remote", "publisher":"fixture",
        "location":{"kind":"https","endpoint":"https://catalog.example.test/ix-index.json"}
    }))
    .unwrap()
}

#[test]
#[trace("FR-052-AC-2", "FR-061-AC-2", "FR-060-AC-7")]
fn a_cached_match_without_bytes_cannot_secure_approval_or_write_state() {
    let fixture = Fixture::new();
    let package = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let source = remote_source();
    let cache = CatalogCache::new(fixture.root.with_file_name("operator-cache"));
    let index = Index(fs::read(&fixture.catalog.index).unwrap());
    let request = |mode, now| SearchRequest {
        query: Some("tool"),
        source: None,
        mode,
        now,
    };
    let fresh = Marketplace::try_new([source.clone()], cache.clone(), index)
        .unwrap()
        .search(request(SearchMode::Refresh, 11))
        .unwrap();
    assert!(fresh.failures.is_empty(), "{:?}", fresh.failures);
    assert_eq!(fresh.rows[0].origin, MetadataOrigin::Fetched);
    fs::remove_file(&package.path).unwrap();
    fs::remove_file(&fixture.catalog.index).unwrap();
    let before = files(&fixture.root);
    let market = Marketplace::try_new([source.clone()], cache.clone(), Disconnected).unwrap();
    let cached = market.search(request(SearchMode::Offline, 51)).unwrap();
    assert!(cached.failures.is_empty(), "{:?}", cached.failures);
    let [row] = cached.rows.as_slice() else {
        panic!("expected one cached release")
    };
    assert_eq!(row.origin, MetadataOrigin::Cached);
    assert_eq!(row.age_seconds, 40);
    assert_eq!(row.source, *source.id());
    assert_eq!(row.publisher, *source.publisher());
    assert_eq!(row.version.to_string(), "1.0.0");
    let scope = &fixture.catalog.scope;
    let lock = market
        .resolve(
            ResolutionRequest {
                scope,
                platform: &TargetPlatform::try_new("linux/x86_64").unwrap(),
                roots: &[ModuleRequest {
                    name: ModuleName::try_new("tool").unwrap(),
                    version: "^1".parse().unwrap(),
                    publisher: Some(row.publisher.clone()),
                    source: Some(row.source.clone()),
                }],
                pins: &[],
            },
            SearchMode::Offline,
            52,
        )
        .unwrap()
        .into_lock();
    let sources = [source];
    let provider = CatalogArtifacts::new(
        &sources,
        &cache,
        &Disconnected,
        ArtifactLimits::default(),
        ArtifactAccess::Offline,
    );
    let authority = AuthorityStore::new(scope);
    let installer = Installer::new(
        scope.clone(),
        &provider,
        &authority,
        Some(&fixture.admission),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    let plan = installer.plan(lock, true, None).unwrap();
    let mut inspected = Vec::new();
    let denied = plan.authorize(|selection| {
        for item in selection.requests() {
            assert_eq!(item.identity.digest, *package.digest());
            provider.release(item, ArtifactAccess::Offline).unwrap();
            if let Err(failure) = provider.open(item, ArtifactAccess::Offline) {
                inspected.push(failure.code());
                return false;
            }
        }
        true
    });
    assert_eq!(inspected, [LifecycleCode::OfflineArtifactMissing]);
    assert_eq!(
        denied.err().unwrap().code(),
        LifecycleCode::ApprovalRequired
    );
    #[cfg(not(feature = "catalog-writer-draft"))]
    assert_eq!(
        plan.check_rollback().unwrap_err().code(),
        LifecycleCode::RollbackIncompatible
    );
    assert_eq!(
        authority
            .trust(&plan.requests().collect::<Vec<_>>())
            .unwrap_err()
            .code(),
        LifecycleCode::RollbackIncompatible
    );
    assert_eq!(files(&fixture.root), before);
}

fn capture(fixture: &Fixture, directory: &Path) -> (LinkCandidate, InstallPlan) {
    let installer = fixture.installer();
    let candidate = installer.capture_link(directory, &Uninterrupted).unwrap();
    let lock = fixture.lock(&[&Package::linked(candidate.digest())]);
    let plan = installer.plan(lock, true, Some(&candidate)).unwrap();
    (candidate, plan)
}

fn publish(
    fixture: &Fixture,
    directory: &Path,
    fault: &dyn LifecycleControl,
) -> Result<Publication, LifecycleError> {
    let (candidate, plan) = capture(fixture, directory);
    fixture.installer().install(
        &plan,
        &plan.authorize(|_| true)?,
        Some(candidate),
        ArtifactAccess::Offline,
        fault,
    )
}

fn launch(
    fixture: &Fixture,
    binding: &ContributionBinding,
    output: &Path,
) -> Result<(), LifecycleCode> {
    fixture
        .installer()
        .authorize(binding)
        .and_then(|lease| {
            lease.start(|pin| {
                assert!(pin.content().join(ENTRYPOINT).is_file());
                fs::copy(pin.content().join("payload.txt"), output).unwrap();
                Ok(())
            })
        })
        .map(|_| ())
        .map_err(|error| error.code())
}

#[test]
#[trace("FR-061-AC-5", "FR-062-AC-1", "FR-064-AC-1")]
fn refused_admission_approval_and_trust_cannot_publish_or_start_an_effect() {
    for code in [
        LifecycleCode::AdmissionRejected,
        LifecycleCode::TrustDenied,
        LifecycleCode::ApprovalRequired,
    ] {
        let fixture = Fixture::new();
        let directory = fixture.link_dir("unapproved");
        let (candidate, plan) = capture(&fixture, &directory);
        let before = files(&fixture.root);
        assert_eq!(
            plan.authorize(|_| false).err().unwrap().code(),
            LifecycleCode::ApprovalRequired
        );
        let installer = fixture.installer();
        let approval = match code {
            LifecycleCode::TrustDenied => {
                fixture.trust.revoke(&directory);
                plan.authorize(|_| true).unwrap()
            }
            LifecycleCode::AdmissionRejected => {
                fixture.admission.change_projection();
                plan.authorize(|_| true).unwrap()
            }
            _ => installer
                .plan(plan.lock().clone(), false, Some(&candidate))
                .unwrap()
                .authorize(|_| true)
                .unwrap(),
        };
        let refused = installer
            .install(
                &plan,
                &approval,
                Some(candidate),
                ArtifactAccess::Offline,
                &Uninterrupted,
            )
            .unwrap_err();
        assert_eq!(refused.code(), code);
        assert!(refused.committed().is_none());
        assert!(installer.list().unwrap().is_empty());
        assert_eq!(
            installer.bindings().unwrap(),
            [] as [ContributionBinding; 0]
        );
        assert!(
            files(&fixture.root)
                .keys()
                .all(|path| before.contains_key(path)
                    || path.extension().is_some_and(|ext| ext == "lock"))
        );
        assert!(!directory.join(STARTED).exists());
    }
}

#[test]
#[trace("FR-064-AC-1", "FR-062-AC-1", "FR-061-AC-6")]
fn replacement_and_revocation_stop_effects_before_the_consumer() {
    let fixture = Fixture::new();
    let directory = fixture.link_dir("first");
    let (stale_link, stale_plan) = capture(&fixture, &directory);
    let approval = stale_plan.authorize(|_| true).unwrap();
    publish(&fixture, &directory, &Uninterrupted).unwrap();
    let installer = fixture.installer();
    let original = installer.bindings().unwrap().pop().unwrap();
    let output = fixture.root.with_file_name("consumer-output");
    fs::write(directory.join("payload.txt"), "replacement").unwrap();
    launch(&fixture, &original, &output).unwrap();
    assert_eq!(fs::read_to_string(&output).unwrap(), "approved fixture");
    fs::remove_file(&output).unwrap();
    let committed = files(&fixture.scope_directory());
    let stale = installer
        .install(
            &stale_plan,
            &approval,
            Some(stale_link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap_err();
    assert_eq!(stale.code(), LifecycleCode::ScopeChanged);
    assert_eq!(files(&fixture.scope_directory()), committed);
    publish(&fixture, &directory, &Uninterrupted).unwrap();
    let active = installer.bindings().unwrap().pop().unwrap();
    assert_eq!(
        launch(&fixture, &original, &output),
        Err(LifecycleCode::ActivationStale)
    );
    assert!(!output.exists());
    launch(&fixture, &active, &output).unwrap();
    assert_eq!(fs::read_to_string(&output).unwrap(), "replacement");
    fs::remove_file(&output).unwrap();
    fixture.trust.revoke(&directory);
    assert_eq!(
        launch(&fixture, &active, &output),
        Err(LifecycleCode::TrustDenied)
    );
    assert!(!output.exists());
}

struct Interrupt {
    after_receipt: Cell<bool>,
    stop: FailurePoint,
}

#[test]
fn read_after_writer_interruption() {
    fixture::in_child(|root, installer| {
        let result = installer.bindings();
        if root.with_file_name("pending").exists() {
            assert_eq!(
                result.unwrap_err().code(),
                LifecycleCode::PublicationUncertain
            );
            return;
        }
        let bindings = result.unwrap();
        let [selected] = bindings.as_slice() else {
            panic!("incomplete registry")
        };
        installer
            .authorize(selected)
            .unwrap()
            .start(|pin| {
                fs::copy(
                    pin.content().join("payload.txt"),
                    root.with_file_name("reader-output"),
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
    });
}

impl LifecycleControl for Interrupt {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == FailurePoint::Installed {
            self.after_receipt.set(true);
        }
        if self.after_receipt.get() && point == self.stop {
            return Err(io::Error::other("activation interrupted"));
        }
        Ok(())
    }
}

#[test]
#[trace("FR-052-AC-3", "FR-062-AC-2", "FR-063-AC-3")]
fn activation_interruptions_reopen_the_exact_authoritative_generation() {
    for stop in [
        FailurePoint::Prepared,
        FailurePoint::ReferenceSync,
        FailurePoint::Activated,
    ] {
        let fixture = Fixture::new();
        publish(&fixture, &fixture.link_dir("prior"), &Uninterrupted).unwrap();
        let prior = fixture.installer().bindings().unwrap().pop().unwrap();
        let next = fixture.link_dir("candidate");
        fs::write(next.join("payload.txt"), "second").unwrap();
        let interrupted = Interrupt {
            after_receipt: Cell::new(false),
            stop,
        };
        let outcome = publish(&fixture, &next, &interrupted);
        let installer = fixture.installer();
        let scope = fixture.scope_directory();
        let marker = scope.join("intent.json");
        let reference = scope.join("current.json");
        let observed = fs::read(&reference).unwrap();
        if marker.is_file() {
            fs::write(fixture.root.with_file_name("pending"), []).unwrap();
        }
        fixture::run_child("read_after_writer_interruption", &fixture.root);
        let observed_bytes = fixture.root.with_file_name("reader-output");
        match stop {
            FailurePoint::Prepared => {
                assert_eq!(
                    fs::read_to_string(&observed_bytes).unwrap(),
                    "approved fixture"
                );
                let error = outcome.unwrap_err();
                assert_eq!(error.code(), LifecycleCode::StorageUnavailable);
                assert_eq!(error.committed().unwrap().phase, CommitPhase::Installed);
                assert_eq!(installer.bindings().unwrap(), std::slice::from_ref(&prior));
                assert_eq!(installer.list().unwrap().len(), 2);
            }
            FailurePoint::ReferenceSync => {
                assert!(!observed_bytes.exists());
                assert_eq!(
                    outcome.unwrap_err().code(),
                    LifecycleCode::PublicationUncertain
                );
                assert!(marker.is_file());
                assert_eq!(
                    installer.list().unwrap_err().code(),
                    LifecycleCode::PublicationUncertain
                );
                assert_eq!(
                    installer.authorize(&prior).err().unwrap().code(),
                    LifecycleCode::PublicationUncertain
                );
                assert_eq!(
                    installer
                        .repair(&fixture::Fault(FailurePoint::ReferenceSync))
                        .unwrap_err()
                        .code(),
                    LifecycleCode::PublicationUncertain
                );
                assert!(marker.is_file());
                installer.repair(&Uninterrupted).unwrap();
            }
            FailurePoint::Activated => {
                assert_eq!(fs::read_to_string(&observed_bytes).unwrap(), "second");
                // The callback lost the result after the durable commit.
                assert_eq!(outcome.unwrap().phase, CommitPhase::Active);
            }
            _ => unreachable!(),
        }
        assert!(!marker.exists());
        assert_eq!(fs::read(&reference).unwrap(), observed);
        let current = installer.bindings().unwrap();
        let [active] = current.as_slice() else {
            panic!("incomplete active set")
        };
        let output = fixture.root.with_file_name("observed");
        launch(&fixture, active, &output).unwrap();
        if stop == FailurePoint::Prepared {
            assert_eq!(active, &prior);
            assert_eq!(fs::read_to_string(output).unwrap(), "approved fixture");
        } else {
            assert_ne!(active, &prior);
            assert_eq!(fs::read_to_string(output).unwrap(), "second");
        }
    }
}
