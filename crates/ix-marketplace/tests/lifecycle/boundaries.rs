// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Persisted record validation, exact selection and absence of side effects.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactOrigin, ArtifactProvider, ArtifactRequest, CommitPhase,
    ContributionBinding, FailurePoint, GenerationId, Installer, LifecycleCode, LifecycleControl,
    LifecycleError, LinkCandidate, LocalArtifacts, Publication, ReceiptAction, Uninterrupted,
};
use ix_marketplace::{
    CatalogCache, CatalogError, CatalogFetcher, CatalogSource, Marketplace, MetadataOrigin,
    ResolutionLock, SearchMode, SearchReport, SearchRequest,
};
#[cfg(feature = "catalog-writer-draft")]
use ix_marketplace::{CatalogErrorCode, lifecycle::TrustId};
use ix_trace_rs::trace;
use serde_json::{Value, json};

#[cfg(feature = "catalog-writer-draft")]
use super::fixture::add;
use super::fixture::{
    Catalog, ENTRYPOINT, Fault, Fixture, FixtureAdmission, Manifest, Package, STARTED, files,
    receipt_action,
};

pub(super) fn declaration(kind: &str, name: &str) -> Value {
    json!({"key":{"kind":kind,"name":name},"members":[]})
}

fn generation_path(fixture: &Fixture, generation: GenerationId) -> PathBuf {
    fixture
        .scope_directory()
        .join("generations")
        .join(format!("{generation}.json"))
}

fn payload(fixture: &Fixture, binding: &ContributionBinding) -> String {
    let installer = fixture.installer();
    let (text, _pin) = installer
        .authorize(binding)
        .unwrap()
        .start(|pin| Ok(fs::read_to_string(pin.content().join("payload.txt")).unwrap()))
        .unwrap();
    text
}

pub(super) struct LocalLink {
    pub(super) directory: PathBuf,
    name: String,
    version: String,
    manifest: Manifest,
}

impl LocalLink {
    pub(super) fn new(fixture: &Fixture, name: &str, version: &str, manifest: Manifest) -> Self {
        Self {
            directory: fixture.link_dir_with(&format!("{name}-{version}"), &manifest),
            name: name.to_owned(),
            version: version.to_owned(),
            manifest,
        }
    }

    pub(super) fn capture(
        &self,
        catalog: &Catalog,
        installer: &Installer<'_, FixtureAdmission>,
    ) -> Result<(LinkCandidate, ResolutionLock), LifecycleError> {
        let link = installer.capture_link(&self.directory, &Uninterrupted)?;
        let package = Package::linked_release(
            link.digest(),
            &self.name,
            &self.version,
            self.manifest.clone(),
        );
        Ok((link, catalog.lock(&[&package])))
    }

    pub(super) fn install(
        &self,
        catalog: &Catalog,
        installer: &Installer<'_, FixtureAdmission>,
        activate: bool,
        control: &dyn LifecycleControl,
    ) -> Result<Publication, LifecycleError> {
        let (link, lock) = self.capture(catalog, installer)?;
        let plan = installer.plan(lock, activate, Some(&link))?;
        let approval = plan.authorize(|_| true)?;
        installer.install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            control,
        )
    }
}

#[test]
#[trace("FR-060-AC-4")]
fn altered_persisted_records_are_invalid_and_authorize_nothing() {
    let fixture = Fixture::new();
    let tool = LocalLink::new(&fixture, "tool", "1.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    let published = tool
        .install(&fixture.catalog, &installer, true, &Uninterrupted)
        .unwrap();
    let binding = installer.bindings().unwrap().into_iter().next().unwrap();

    let generation = generation_path(&fixture, published.generation);
    let reference = fixture.scope_directory().join("current.json");
    let enrolled = fixture.root.join("module-lifecycle/v1/enrolled");
    let enrollment = fs::read_dir(enrolled).unwrap().next().unwrap().unwrap();
    let enrollment = enrollment.path();
    let other_scope = [0_u8; 32];
    for (record, object, field, value) in [
        (&generation, "", "extra", json!(true)),
        (&generation, "/receipts/0", "extra", json!(true)),
        (&generation, "/active/0", "extra", json!(true)),
        (&generation, "/scope", "root", json!("/other")),
        (&generation, "/scope", "project", json!("/other")),
        (&generation, "/receipts/0/id", "scope", json!(other_scope)),
        (&generation, "/active/0/id", "scope", json!(other_scope)),
        (&generation, "/receipts/0/id", "generation", json!(0)),
        (
            &generation,
            "/receipts/0/artifact",
            "digest",
            json!("sha256:bad"),
        ),
        (
            &generation,
            "/receipts/0/artifact",
            "version",
            json!("1..0"),
        ),
        (
            &generation,
            "/receipts/0/artifact",
            "module",
            json!("fixture/../tool"),
        ),
        (&generation, "", "version", json!(3)),
        (&reference, "", "extra", json!(true)),
        (&reference, "", "id", json!("one")),
        (&reference, "", "version", json!(2)),
        (&enrollment, "", "extra", json!(true)),
        (&enrollment, "", "root", json!("/other")),
    ] {
        let original = fs::read(record).unwrap();
        let mut document: Value = serde_json::from_slice(&original).unwrap();
        document
            .pointer_mut(object)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(field.to_owned(), value);
        fs::write(record, document.to_string()).unwrap();

        let reopened = fixture.installer();
        let case = format!("{} {object}/{field}", record.display());
        assert_eq!(
            [
                reopened.list().err().map(|error| error.code()),
                reopened.bindings().err().map(|error| error.code()),
                reopened.authorize(&binding).err().map(|error| error.code()),
            ],
            [Some(LifecycleCode::StateInvalid); 3],
            "{case}"
        );
        fs::write(record, original).unwrap();
    }
    assert!(fixture.installer().authorize(&binding).is_ok());
}

/// Version 2 is a known format that only the draft catalog writer supports.
#[cfg(not(feature = "catalog-writer-draft"))]
#[test]
#[trace("FR-060-AC-9")]
fn a_catalog_generation_is_refused_and_authorizes_nothing_in_the_default_build() {
    let fixture = Fixture::new();
    let tool = LocalLink::new(&fixture, "tool", "1.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    let published = tool
        .install(&fixture.catalog, &installer, true, &Uninterrupted)
        .unwrap();
    let binding = installer.bindings().unwrap().into_iter().next().unwrap();
    let generation = generation_path(&fixture, published.generation);
    let mut document: Value = serde_json::from_slice(&fs::read(&generation).unwrap()).unwrap();
    *document.get_mut("version").unwrap() = json!(2);
    fs::write(&generation, document.to_string()).unwrap();
    let retained = files(&fixture.root);

    let reopened = fixture.installer();
    assert_eq!(
        [
            reopened.list().err().map(|error| error.code()),
            reopened.bindings().err().map(|error| error.code()),
            reopened.authorize(&binding).err().map(|error| error.code()),
        ],
        [Some(LifecycleCode::RollbackIncompatible); 3]
    );
    assert_eq!(files(&fixture.root), retained);
}

/// Remote catalog that counts how often its transport is used.
struct RemoteCatalog<'a> {
    index: &'a Path,
    fetches: &'a Cell<usize>,
}

impl CatalogFetcher for RemoteCatalog<'_> {
    fn fetch(&self, _source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        self.fetches.set(self.fetches.get() + 1);
        Ok(fs::read(self.index).unwrap())
    }
}

#[test]
#[trace("FR-061-AC-2")]
fn offline_discovery_uses_cached_metadata_and_cannot_replace_a_missing_dependency() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let profile = fixture.publish("profile", "1.0.0", Manifest::profile("tool"));
    let source: CatalogSource = serde_json::from_value(json!({
        "id":"remote",
        "publisher":"fixture",
        "location":{"kind":"https","endpoint":"https://catalog.example.test/ix-index.json"},
    }))
    .unwrap();
    let fetches = Cell::new(0);
    let marketplace = Marketplace::try_new(
        [source],
        CatalogCache::new(fixture.root.with_file_name("remote-cache")),
        RemoteCatalog {
            index: &fixture.catalog.index,
            fetches: &fetches,
        },
    )
    .unwrap();
    let origins = |mode, now| {
        let SearchReport { rows, failures, .. } = marketplace
            .search(SearchRequest {
                query: None,
                source: None,
                mode,
                now,
            })
            .unwrap();
        assert!(failures.is_empty());
        rows.into_iter().map(|row| row.origin).collect::<Vec<_>>()
    };
    assert_eq!(
        origins(SearchMode::Refresh, 1),
        [MetadataOrigin::Fetched; 2]
    );
    assert_eq!(fetches.get(), 1);
    assert_eq!(origins(SearchMode::Offline, 2), [MetadataOrigin::Cached; 2]);
    assert_eq!(fetches.get(), 1);

    let lock = fixture.catalog.resolve("profile");
    fs::remove_file(&tool.path).unwrap();
    assert!(profile.path.is_file());
    let sources = [fixture.catalog.source.clone()];
    let provider = LocalArtifacts::new(&sources);
    for (module, expected) in [
        ("profile", Ok(())),
        ("tool", Err(LifecycleCode::OfflineArtifactMissing)),
    ] {
        let dependency = lock
            .artifacts()
            .iter()
            .find(|node| node.identity().module.name() == module)
            .unwrap();
        assert_eq!(
            provider
                .open(
                    ArtifactRequest {
                        scope: &fixture.catalog.scope,
                        identity: dependency.identity(),
                        origin: &ArtifactOrigin::Catalog,
                    },
                    ArtifactAccess::Offline,
                )
                .map(|_| ())
                .map_err(|error| error.code()),
            expected,
            "{module}"
        );
    }
    assert!(fixture.installer().list().unwrap().is_empty());
    assert_eq!(fetches.get(), 1);
}

fn install_link(fixture: &Fixture, link: LinkCandidate, activate: bool) -> Publication {
    let installer = fixture.installer();
    let lock = fixture.lock(&[&Package::linked(link.digest())]);
    let plan = installer.plan(lock, activate, Some(&link)).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    installer
        .install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap()
}

#[test]
#[trace("FR-061-AC-6")]
fn edited_link_source_is_selected_only_after_a_second_approved_activation() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let directory = fixture.link_dir("one");
    let first = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let first_lock = fixture.lock(&[&Package::linked(first.digest())]);
    install_link(&fixture, first, true);
    let selected = || {
        let binding = installer.bindings().unwrap().into_iter().next().unwrap();
        installer
            .select(&binding.module, &binding.contribution)
            .unwrap()
    };
    let approved = selected();

    fs::write(directory.join("payload.txt"), "edited fixture").unwrap();
    assert_eq!(selected(), approved);
    assert_eq!(payload(&fixture, &approved), "approved fixture");

    let second = installer.capture_link(&directory, &Uninterrupted).unwrap();
    assert_eq!(
        installer
            .plan(first_lock, true, Some(&second))
            .unwrap_err()
            .code(),
        LifecycleCode::ArtifactMismatch
    );
    let lock = fixture.lock(&[&Package::linked(second.digest())]);
    let plan = installer.plan(lock, true, Some(&second)).unwrap();
    assert_eq!(
        plan.authorize(|_| false).err().unwrap().code(),
        LifecycleCode::ApprovalRequired
    );
    assert_eq!(selected(), approved);

    let inactive = install_link(&fixture, second, false);
    assert_eq!(inactive.phase, CommitPhase::Installed);
    assert_eq!(selected(), approved);
    assert_eq!(payload(&fixture, &approved), "approved fixture");

    let third = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let active = install_link(&fixture, third, true);
    assert_eq!(active.receipts, inactive.receipts);
    let replaced = selected();
    assert_eq!(active.receipts, [replaced.receipt]);
    assert_eq!(payload(&fixture, &replaced), "edited fixture");
    assert_eq!(
        installer.authorize(&approved).err().unwrap().code(),
        LifecycleCode::ActivationStale
    );
}

/// Reopens the scope between receipt publication and activation.
struct ReadBeforeActivation<'a> {
    fixture: &'a Fixture,
    previous: &'a [ContributionBinding],
    observed: Cell<bool>,
}

impl LifecycleControl for ReadBeforeActivation<'_> {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == FailurePoint::Installed {
            let reader = self.fixture.installer();
            let versions: Vec<_> = reader
                .list()
                .unwrap()
                .iter()
                .map(|row| (row.artifact.version.to_string(), row.activation.is_some()))
                .collect();
            assert_eq!(
                versions,
                [("1.0.0".to_owned(), true), ("2.0.0".to_owned(), false)]
            );
            assert_eq!(reader.bindings().unwrap(), self.previous);
            self.observed.set(true);
        }
        Ok(())
    }
}

#[test]
#[trace("FR-062-AC-2")]
fn readers_see_the_old_active_set_until_routes_and_data_switch_together() {
    let fixture = Fixture::new();
    let first = LocalLink::new(
        &fixture,
        "tool",
        "1.0.0",
        Manifest::declaring(json!([
            declaration("command", "tool"),
            declaration("element", "template"),
        ])),
    );
    let second = LocalLink::new(
        &fixture,
        "tool",
        "2.0.0",
        Manifest::declaring(json!([
            declaration("command", "renamed"),
            declaration("element", "replacement"),
        ])),
    );
    let installer = fixture.installer();
    first
        .install(&fixture.catalog, &installer, true, &Uninterrupted)
        .unwrap();
    let previous = installer.bindings().unwrap();
    assert_eq!(previous.len(), 2);

    let control = ReadBeforeActivation {
        fixture: &fixture,
        previous: &previous,
        observed: Cell::new(false),
    };
    let result = second
        .install(&fixture.catalog, &installer, true, &control)
        .unwrap();
    assert!(control.observed.get());

    let reader = fixture.installer();
    assert_eq!(reader.scope_plan().unwrap().generation(), result.generation);
    let current = reader.bindings().unwrap();
    let names: Vec<_> = current
        .iter()
        .map(|binding| binding.contribution.name.as_str())
        .collect();
    assert_eq!(names, ["renamed", "replacement"]);
    let activation = current.first().unwrap().activation;
    assert_ne!(activation, previous.first().unwrap().activation);
    assert!(
        current
            .iter()
            .all(|binding| binding.activation == activation
                && result.receipts == [binding.receipt])
    );
}

/// Every file outside the lifecycle store, plus any mark left by a started package.
pub(super) fn outside_lifecycle(fixture: &Fixture) -> BTreeMap<PathBuf, Vec<u8>> {
    let store = fixture.root.join("module-lifecycle");
    let mut files = files(fixture.root.parent().unwrap());
    files.retain(|path, _| !path.starts_with(&store) || path.ends_with(STARTED));
    files
}

#[test]
#[trace("FR-062-AC-7")]
fn lifecycle_operations_start_nothing_and_preserve_unrelated_state() {
    let fixture = Fixture::new();
    let first = LocalLink::new(&fixture, "tool", "1.0.0", Manifest::command("tool"));
    let second = LocalLink::new(
        &fixture,
        "tool",
        "2.0.0",
        Manifest::declaring(json!([
            declaration("command", "tool"),
            declaration("server", "tool"),
        ])),
    );
    let third = LocalLink::new(&fixture, "tool", "3.0.0", Manifest::command("tool"));
    let link = fixture.link_dir("one");
    for sentinel in ["state/plugins/legacy.json", "downstream/.ix/project.json"] {
        let path = fixture.root.with_file_name(sentinel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, sentinel).unwrap();
    }
    let before = outside_lifecycle(&fixture);
    assert!(before.keys().any(|path| path.ends_with("legacy.json")));

    let installer = fixture.installer();
    let initial = first
        .install(&fixture.catalog, &installer, true, &Uninterrupted)
        .unwrap();
    let key = installer.bindings().unwrap().into_iter().next().unwrap();
    let upgraded = second
        .install(&fixture.catalog, &installer, true, &Uninterrupted)
        .unwrap();
    assert_eq!(installer.list().unwrap().len(), 2);
    let captured = installer.capture_link(&link, &Uninterrupted).unwrap();
    install_link(&fixture, captured, true);
    receipt_action(&installer, ReceiptAction::Rollback, &initial.receipts).unwrap();
    receipt_action(&installer, ReceiptAction::Uninstall, &upgraded.receipts).unwrap();
    assert_eq!(
        third
            .install(
                &fixture.catalog,
                &installer,
                false,
                &Fault(FailurePoint::ReferenceSync),
            )
            .unwrap_err()
            .code(),
        LifecycleCode::PublicationUncertain
    );
    installer.repair(&Uninterrupted).unwrap();
    installer.reclaim().unwrap();
    assert_eq!(installer.list().unwrap().len(), 3);

    let binding = installer.select(&key.module, &key.contribution).unwrap();
    assert_eq!(initial.receipts, [binding.receipt]);
    let (entrypoint, _pin) = installer
        .authorize(&binding)
        .unwrap()
        .start(|pin| Ok(pin.content().join(ENTRYPOINT)))
        .unwrap();
    assert_eq!(outside_lifecycle(&fixture), before);

    // The packaged entrypoint does leave a mark when something runs it.
    assert!(
        Command::new("sh")
            .arg(&entrypoint)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(outside_lifecycle(&fixture).len(), before.len() + 1);
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-117-AC-1")]
fn reordered_declarations_bind_external_members_to_the_exact_locked_receipts() {
    let fixture = Fixture::new();
    let member = |module: &str, name: &str| {
        json!({
            "module":format!("fixture/{module}"),
            "kind":"command",
            "name":name,
        })
    };
    let commands = || {
        Manifest::declaring(json!([
            declaration("command", "beta"),
            declaration("command", "alpha"),
        ]))
    };
    let older = fixture.publish("tool", "0.9.0", commands());
    fixture.publish("tool", "1.0.0", commands());
    fixture.publish("helper", "1.0.0", Manifest::command("helper"));
    let reordered = json!([
        {
            "key":{"kind":"profile","name":"development"},
            "members":[member("tool", "beta"), member("tool", "alpha"), member("helper", "helper")],
        },
        declaration("command", "profile"),
    ]);
    fixture.publish("profile", "1.0.0", Manifest::declaring(reordered.clone()));
    let installer = fixture.installer();
    let alternate = add(&installer, fixture.lock(&[&older]), false, &Uninterrupted).unwrap();

    let lock = fixture.catalog.resolve("profile");
    let locked = lock
        .artifacts()
        .iter()
        .find(|node| node.identity().module.name() == "profile")
        .unwrap();
    assert_ne!(json!(locked.contributions()), reordered);
    let result = add(&installer, lock, true, &Uninterrupted).unwrap();

    let rows = installer.list().unwrap();
    let selected = |name: &str| {
        let row = rows
            .iter()
            .find(|row| row.artifact.module.name() == name && row.activation.is_some())
            .unwrap();
        json!([row.artifact.module, row.receipt])
    };
    let generation: Value =
        serde_json::from_slice(&fs::read(generation_path(&fixture, result.generation)).unwrap())
            .unwrap();
    let receipt = generation
        .get("receipts")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|receipt| receipt.pointer("/artifact/module") == Some(&json!("fixture/profile")))
        .unwrap();
    assert_eq!(
        receipt.get("dependencies").unwrap(),
        &json!([selected("helper"), selected("tool")])
    );
    assert!(
        !result
            .receipts
            .contains(alternate.receipts.first().unwrap())
    );
    assert!(
        files(fixture.root.parent().unwrap())
            .keys()
            .all(|path| !path.ends_with(STARTED))
    );
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace("FR-118-AC-3")]
fn linked_external_members_need_an_exact_selection_and_local_trust() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let manifest = Manifest::profile("tool");
    let installer = fixture.installer();
    let denied = fixture.link_dir_with("one", &manifest);
    let allowed = fixture.link_dir_with("two", &manifest);
    let link = installer.capture_link(&denied, &Uninterrupted).unwrap();
    let package = Package::linked_with(link.digest(), manifest);
    let exact = fixture.lock_with_edges(&[&package, &tool], &["tool"]);

    // A lock that names the member without selecting its owner is refused before planning.
    let mut unselected = serde_json::to_value(&exact).unwrap();
    let artifacts = unselected.get_mut("artifacts").unwrap();
    artifacts
        .as_array_mut()
        .unwrap()
        .retain(|node| node.pointer("/artifact/module") == Some(&json!("fixture/linked")));
    *artifacts.pointer_mut("/0/dependencies").unwrap() = json!([]);
    let decode =
        |lock: &Value| ResolutionLock::decode(lock.to_string().as_bytes(), &fixture.catalog.scope);
    assert_eq!(
        decode(&unselected).unwrap_err().code(),
        CatalogErrorCode::ResolutionLockInvalid
    );
    // Omitting the member from the lock disagrees with the captured manifest.
    *unselected
        .pointer_mut("/artifacts/0/contributions")
        .unwrap() = json!([declaration("command", "linked")]);
    let omitted = decode(&unselected).unwrap();
    let attempt = |link: LinkCandidate, lock: &ResolutionLock| {
        let plan = installer.plan(lock.clone(), true, Some(&link)).unwrap();
        let approval = plan.authorize(|_| true).unwrap();
        installer
            .install(
                &plan,
                &approval,
                Some(link),
                ArtifactAccess::Offline,
                &Uninterrupted,
            )
            .map(|publication| publication.phase)
            .map_err(|error| error.code())
    };
    assert_eq!(
        attempt(link, &omitted),
        Err(LifecycleCode::AdmissionRejected)
    );

    // The catalog grant for the same module does not cover the revoked directory.
    let link = installer.capture_link(&denied, &Uninterrupted).unwrap();
    fixture.trust.authorize_module("linked", Some(TrustId(9)));
    fixture.trust.revoke(link.directory());
    assert_eq!(attempt(link, &exact), Err(LifecycleCode::TrustDenied));
    assert!(installer.list().unwrap().is_empty());

    let link = installer.capture_link(&allowed, &Uninterrupted).unwrap();
    assert_eq!(attempt(link, &exact), Ok(CommitPhase::Active));
    let bindings = installer.bindings().unwrap();
    assert_eq!(bindings.len(), 2);
}
