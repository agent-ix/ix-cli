// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Refusals at the archive, trust, approval, ownership and grant guards.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, CommitPhase, ContributionBinding, FailurePoint, Installer,
    LifecycleCause, LifecycleCode, LifecycleControl, LifecycleError, LocalArtifacts, Publication,
    ReceiptAction, ReceiptId, TrustId, Uninterrupted,
};
use ix_marketplace::{ArtifactDigest, InstallScope};
use ix_trace_rs::trace;
use serde_json::json;
use tar::EntryType;

use super::boundaries::{declaration, outside_lifecycle};
use super::fixture::{
    ENTRYPOINT, Fixture, FixtureAdmission, Manifest, Package, add, files, operation, receipt_action,
};
use super::review_regressions::Recording;

struct Member<'a> {
    name: &'a str,
    kind: EntryType,
    target: &'a str,
    bytes: &'a [u8],
}

const fn file<'a>(name: &'a str, bytes: &'a [u8]) -> Member<'a> {
    Member {
        name,
        kind: EntryType::Regular,
        target: "",
        bytes,
    }
}

const fn special<'a>(name: &'a str, kind: EntryType, target: &'a str) -> Member<'a> {
    Member {
        name,
        kind,
        target,
        bytes: b"",
    }
}

/// Writes header names verbatim, including the paths that archive builders refuse.
fn raw_archive(members: &[Member<'_>]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for member in members {
        let mut header = tar::Header::new_ustar();
        let fields = header.as_old_mut();
        for (field, value) in [
            (&mut fields.name, member.name),
            (&mut fields.linkname, member.target),
        ] {
            field
                .get_mut(..value.len())
                .unwrap()
                .copy_from_slice(value.as_bytes());
        }
        header.set_entry_type(member.kind);
        header.set_mode(0o600);
        header.set_size(u64::try_from(member.bytes.len()).unwrap());
        header.set_cksum();
        tar.append(&header, member.bytes).unwrap();
    }
    tar.into_inner().unwrap()
}

fn install_bounded(
    fixture: &Fixture,
    package: &Package,
    limits: ArtifactLimits,
) -> Result<CommitPhase, LifecycleCode> {
    let installer = Installer::new(
        fixture.catalog.scope.clone(),
        &fixture.catalog,
        &fixture.trust,
        Some(&fixture.admission),
        &fixture.reservations,
        limits,
    )
    .unwrap();
    add(&installer, fixture.lock(&[package]), true, &Uninterrupted)
        .map(|publication| publication.phase)
        .map_err(|error| error.code())
}

/// Requires a refused install that keeps the prior generation and every file outside the store.
fn refused_unchanged(
    fixture: &Fixture,
    package: &Package,
    limits: ArtifactLimits,
    code: LifecycleCode,
    case: &str,
) {
    let generation = fixture.installer().scope_plan().unwrap().generation();
    let before = outside_lifecycle(fixture);
    let outcome = install_bounded(fixture, package, limits);
    assert_eq!(outcome, Err(code), "{case}");
    assert_eq!(outside_lifecycle(fixture), before, "{case}");
    let after = fixture.installer().scope_plan().unwrap().generation();
    assert_eq!(after, generation, "{case}");
}

#[test]
#[trace(
    "FR-203-AC-1",
    "FR-203-AC-2",
    "FR-203-AC-3",
    "FR-203-AC-4",
    "FR-203-AC-5",
    "FR-203-AC-6",
    "FR-203-AC-7",
    "FR-203-AC-8"
)]
fn withdrawal_follows_the_receipt_after_refresh_and_source_removal() {
    use ix_marketplace::lifecycle::{ArtifactOrigin, ArtifactProvider, ArtifactRequest};
    let fixture = Fixture::new();
    let (path, mut history) = super::linked_receipt(&fixture);
    let installer = fixture.installer();
    let catalog = json!("fixture");
    *history.pointer_mut("/receipts/0/origin").unwrap() = json!({"kind":"catalog"});
    *history.pointer_mut("/receipts/0/verification").unwrap() = json!(1);
    *history.pointer_mut("/receipts/0/artifact/source").unwrap() = catalog.clone();
    *history
        .pointer_mut("/receipts/0/lock/artifacts/0/artifact/source")
        .unwrap() = catalog;
    *history.pointer_mut("/active/0/trust/0/1").unwrap() = json!(1);
    let identity: ix_marketplace::ArtifactIdentity =
        serde_json::from_value(history.pointer("/receipts/0/artifact").unwrap().clone()).unwrap();
    let registration = fixture
        .catalog
        .registration(ArtifactRequest {
            scope: &fixture.catalog.scope,
            identity: &identity,
            origin: &ArtifactOrigin::Catalog,
        })
        .unwrap();
    let fields = super::receipt_fields(&mut history);
    fields.insert("registration".to_owned(), json!(registration));
    fields.insert("review".to_owned(), json!(null));
    fs::write(&path, history.to_string()).unwrap();
    let binding = bound(&installer, "linked", "linked");
    let directory = fixture.root.join("marketplace");
    fs::create_dir_all(&directory).unwrap();
    let ledger = directory.join(format!("withdrawals-{}.json", hex::encode(registration)));
    let retain = |status: &str, revision: u64| {
        let decisions = json!([{
            "module":identity.module,"version":identity.version,"digests":[identity.digest],
            "status":status, "reason":"Incorrect output", "revision":revision, "replacement":"1.1.0"
        }]);
        fs::write(&ledger, decisions.to_string()).unwrap();
    };
    retain("advisory", 2);
    assert!(installer.authorize(&binding).is_ok());
    retain("blocked", 3);
    fixture.publish("linked", "1.0.0", Manifest::command("linked"));
    fs::remove_file(&fixture.catalog.index).unwrap();
    let before = files(&fixture.root);
    let blocked = installer.authorize(&binding).err().unwrap();
    assert_eq!(blocked.code(), LifecycleCode::ReleaseWithdrawn);
    assert!(blocked.to_string().contains("1.1.0"));
    assert_eq!(installer.bindings().unwrap(), Vec::new());
    assert_eq!(files(&fixture.root), before);
    retain("lifted", 4);
    assert!(installer.authorize(&binding).is_ok());
    fixture.trust.authorize_module("linked", None);
    assert_eq!(
        installer.authorize(&binding).err().unwrap().code(),
        LifecycleCode::TrustDenied
    );
}

/// A scope with one active module and an unpublished tool release.
fn installed_prior() -> (Fixture, Package) {
    let fixture = Fixture::new();
    let prior = fixture.publish("prior", "1.0.0", Manifest::command("prior"));
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let lock = fixture.lock(&[&prior]);
    add(&fixture.installer(), lock, true, &Uninterrupted).unwrap();
    (fixture, tool)
}

#[test]
#[trace("FR-061-AC-4")]
fn unsafe_archives_preserve_everything_outside_staging() {
    let (fixture, tool) = installed_prior();
    let sentinel = fixture.root.join("sentinel");
    fs::write(&sentinel, "untouched").unwrap();
    let absolute = sentinel.to_str().unwrap();
    let manifest = serde_json::to_vec(&Manifest::command("tool")).unwrap();

    // The staged tree sits five directories below the state root.
    for (case, members) in [
        ("traversal", vec![file("../../../../../sentinel", b"lost")]),
        ("new file", vec![file("../../../../../created", b"new")]),
        ("inner traversal", vec![file("bin/../../escaped", b"lost")]),
        ("absolute", vec![file(absolute, b"lost")]),
        ("dot alias", vec![file("./payload", b"alias")]),
        (
            "symlink",
            vec![special("payload", EntryType::Symlink, absolute)],
        ),
        (
            "hard link",
            vec![special("payload", EntryType::Link, absolute)],
        ),
        ("fifo", vec![special("payload", EntryType::Fifo, "")]),
        ("device", vec![special("payload", EntryType::Char, "")]),
        (
            "duplicate",
            vec![file("payload", b"one"), file("payload", b"two")],
        ),
        (
            "file as directory",
            vec![file("payload", b"one"), file("payload/child", b"two")],
        ),
        (
            "directory as file",
            vec![
                special("payload/", EntryType::Directory, ""),
                file("payload", b"two"),
            ],
        ),
    ] {
        let mut complete = vec![file("manifest.json", &manifest)];
        complete.extend(members);
        let package = tool.with_archive(&raw_archive(&complete));
        refused_unchanged(
            &fixture,
            &package,
            ArtifactLimits::default(),
            LifecycleCode::UnsafeArtifact,
            case,
        );
    }
}

#[test]
#[trace("FR-061-AC-4")]
fn a_package_of_128_mib_installs_with_the_default_limits_and_a_larger_one_does_not() {
    const LIMIT: usize = 128 * 1024 * 1024;
    const BLOCK: usize = 512;
    let manifest = serde_json::to_vec(&Manifest::command("tool")).unwrap();
    let overhead = raw_archive(&[file("manifest.json", &manifest), file("payload", b"")]).len();
    let mut payload = vec![0; LIMIT - overhead];
    for (size, expected) in [
        (LIMIT, Ok(CommitPhase::Active)),
        (LIMIT + BLOCK, Err(LifecycleCode::ArtifactLimitExceeded)),
    ] {
        payload.resize(size - overhead, 0);
        let bytes = raw_archive(&[file("manifest.json", &manifest), file("payload", &payload)]);
        assert_eq!(bytes.len(), size);
        let fixture = Fixture::new();
        let package = fixture
            .publish("tool", "1.0.0", Manifest::command("tool"))
            .with_archive(&bytes);
        assert_eq!(
            install_bounded(&fixture, &package, ArtifactLimits::default()),
            expected,
            "{size}"
        );
    }
}

#[test]
#[trace("FR-061-AC-4")]
fn archives_over_any_limit_are_refused_and_exact_limits_are_accepted() {
    let (fixture, tool) = installed_prior();
    let manifest = serde_json::to_vec(&Manifest::command("tool")).unwrap();
    let payload = b"payload";
    let bytes = raw_archive(&[file("manifest.json", &manifest), file("payload", payload)]);
    let package = tool.with_archive(&bytes);
    let exact = ArtifactLimits {
        package_bytes: u64::try_from(bytes.len()).unwrap(),
        expanded_bytes: u64::try_from(manifest.len() + payload.len()).unwrap(),
        entries: 2,
    };
    for (case, limits) in [
        (
            "package bytes",
            ArtifactLimits {
                package_bytes: exact.package_bytes - 1,
                ..exact
            },
        ),
        (
            "expanded bytes",
            ArtifactLimits {
                expanded_bytes: exact.expanded_bytes - 1,
                ..exact
            },
        ),
        (
            "entries",
            ArtifactLimits {
                entries: exact.entries - 1,
                ..exact
            },
        ),
    ] {
        refused_unchanged(
            &fixture,
            &package,
            limits,
            LifecycleCode::ArtifactLimitExceeded,
            case,
        );
    }

    // Limits also bound retained content, so the exact case uses a scope with no other module.
    let fresh = Fixture::new();
    let accepted = fresh
        .publish("tool", "1.0.0", Manifest::command("tool"))
        .with_archive(&bytes);
    assert_eq!(
        install_bounded(&fresh, &accepted, exact),
        Ok(CommitPhase::Active)
    );
}

/// Runs an action when an operation reaches one boundary.
struct At<F>(FailurePoint, F);

impl<F: Fn()> LifecycleControl for At<F> {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == self.0 {
            (self.1)();
        }
        Ok(())
    }
}

#[test]
#[trace("FR-061-AC-3")]
fn an_untrusted_source_or_publisher_publishes_nothing() {
    let fixture = Fixture::new();
    let prior = fixture.publish("prior", "1.0.0", Manifest::command("prior"));
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let published = add(
        &fixture.installer(),
        fixture.lock(&[&prior]),
        true,
        &Uninterrupted,
    )
    .unwrap();
    let before = outside_lifecycle(&fixture);
    let sources = [fixture.catalog.source.clone()];
    let provider = Recording {
        inner: LocalArtifacts::new(&sources),
        releases: RefCell::default(),
        opens: Cell::new(0),
    };
    let installer = Installer::new(
        fixture.catalog.scope.clone(),
        &provider,
        &fixture.trust,
        Some(&fixture.admission),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    let denied = |control: &dyn LifecycleControl| {
        let refusal = add(&installer, fixture.lock(&[&tool]), true, control).unwrap_err();
        assert_eq!(refusal.code(), LifecycleCode::TrustDenied);
        assert_eq!(
            installer.scope_plan().unwrap().generation(),
            published.generation
        );
    };

    for (source, publisher) in [("other", "fixture"), ("fixture", "other")] {
        fixture.trust.trust_only(source, publisher);
        denied(&Uninterrupted);
        assert_eq!(provider.opens.get(), 0);
        assert!(provider.releases.borrow().is_empty());
    }

    // Trust can also end after retrieval and before publication.
    fixture.trust.trust_only("fixture", "fixture");
    denied(&At(FailurePoint::Staged, || {
        fixture.trust.trust_only("other", "fixture");
    }));
    assert_eq!(provider.opens.get(), 1);
    assert_eq!(outside_lifecycle(&fixture), before);

    fixture.trust.trust_only("fixture", "fixture");
    add(&installer, fixture.lock(&[&tool]), true, &Uninterrupted).unwrap();
    assert_eq!(installer.bindings().unwrap().len(), 2);
}

#[test]
#[trace("FR-062-AC-8")]
fn a_user_route_blocks_projects_and_independent_projects_may_share_one() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let user = fixture.installer();
    let owner = add(&user, fixture.lock(&[&tool]), true, &Uninterrupted).unwrap();
    let catalogs = [fixture.project("left"), fixture.project("right")];
    let projects = catalogs
        .each_ref()
        .map(|item| item.installer(&fixture.trust, &fixture.admission, &fixture.reservations));
    let conflict = |result: Result<Publication, LifecycleError>| {
        let refusal = result.unwrap_err();
        assert_eq!(refusal.code(), LifecycleCode::ActivationRejected);
        assert_eq!(refusal.cause(), Some(LifecycleCause::RouteConflict));
    };

    for (catalog, project) in catalogs.iter().zip(&projects) {
        conflict(add(project, catalog.lock(&[&tool]), true, &Uninterrupted));
        assert_eq!(project.bindings().unwrap(), [] as [ContributionBinding; 0]);
        assert_eq!(user.bindings().unwrap().len(), 1);
    }

    receipt_action(&user, ReceiptAction::Uninstall, &owner.receipts).unwrap();
    for (catalog, project) in catalogs.iter().zip(&projects) {
        let active = add(project, catalog.lock(&[&tool]), true, &Uninterrupted).unwrap();
        let bindings = project.bindings().unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(active.receipts, [bindings.first().unwrap().receipt]);
    }
    conflict(add(&user, fixture.lock(&[&tool]), true, &Uninterrupted));
    assert_eq!(user.bindings().unwrap(), [] as [ContributionBinding; 0]);
}

#[test]
#[trace("FR-062-AC-11")]
fn activation_refusals_name_their_cause_and_preserve_the_active_set() {
    let mut fixture = Fixture::new();
    fixture.reservations.insert("modules".to_owned());
    let first = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let second = fixture.publish("tool", "2.0.0", Manifest::command("tool"));
    let rival = fixture.publish("rival", "1.0.0", Manifest::command("tool"));
    let reserved = fixture.publish("reserved", "1.0.0", Manifest::command("modules"));
    fixture.publish("profile", "1.0.0", Manifest::profile("tool"));
    let installer = fixture.installer();
    let older = add(&installer, fixture.lock(&[&first]), false, &Uninterrupted).unwrap();
    // The resolver selects the newest tool, so the active profile pins version 2.0.0.
    add(
        &installer,
        fixture.catalog.resolve("profile"),
        true,
        &Uninterrupted,
    )
    .unwrap();
    let newer = add(&installer, fixture.lock(&[&second]), false, &Uninterrupted).unwrap();
    let active = installer.bindings().unwrap();
    assert_eq!(active.len(), 2);
    let both = [older.receipts.clone(), newer.receipts].concat();

    for (result, cause) in [
        (
            add(&installer, fixture.lock(&[&reserved]), true, &Uninterrupted),
            LifecycleCause::ReservedRoute,
        ),
        (
            add(&installer, fixture.lock(&[&rival]), true, &Uninterrupted),
            LifecycleCause::RouteConflict,
        ),
        (
            receipt_action(&installer, ReceiptAction::Rollback, &both),
            LifecycleCause::ModuleConflict,
        ),
        (
            receipt_action(&installer, ReceiptAction::Rollback, &older.receipts),
            LifecycleCause::DependencyInactive,
        ),
    ] {
        let refusal = result.unwrap_err();
        assert_eq!(refusal.code(), LifecycleCode::ActivationRejected);
        assert_eq!(refusal.cause(), Some(cause));
        assert_eq!(installer.bindings().unwrap(), active);
    }
}

#[test]
#[trace("FR-063-AC-5")]
fn an_enrolled_scope_without_its_reference_is_invalid() {
    for last_receipt_removed in [false, true] {
        let fixture = Fixture::new();
        let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
        let helper = fixture.publish("helper", "1.0.0", Manifest::command("helper"));
        let installer = fixture.installer();
        let published = add(&installer, fixture.lock(&[&tool]), true, &Uninterrupted).unwrap();
        let binding = installer.bindings().unwrap().into_iter().next().unwrap();
        if last_receipt_removed {
            receipt_action(&installer, ReceiptAction::Uninstall, &published.receipts).unwrap();
            assert!(installer.list().unwrap().is_empty());
        }
        let reference = fixture.scope_directory().join("current.json");
        let bytes = fs::read(&reference).unwrap();
        fs::remove_file(&reference).unwrap();

        let before = files(&fixture.root);
        let reopened = fixture.installer();
        let lock = fixture.lock(&[&helper]);
        assert_eq!(
            [
                reopened.list().err().map(|error| error.code()),
                reopened.bindings().err().map(|error| error.code()),
                reopened.authorize(&binding).err().map(|error| error.code()),
                reopened
                    .repair(&Uninterrupted)
                    .err()
                    .map(|error| error.code()),
                add(&reopened, lock, true, &Uninterrupted)
                    .err()
                    .map(|error| error.code()),
            ],
            [Some(LifecycleCode::StateInvalid); 5],
        );
        assert_eq!(files(&fixture.root), before);

        let catalog = fixture.project("unenrolled");
        let project = catalog.installer(&fixture.trust, &fixture.admission, &fixture.reservations);
        assert!(project.list().unwrap().is_empty());
        fs::write(&reference, bytes).unwrap();
        add(&project, catalog.lock(&[&helper]), true, &Uninterrupted).unwrap();
        assert_eq!(project.list().unwrap().len(), 1);
        assert_eq!(
            installer.list().unwrap().len(),
            usize::from(!last_receipt_removed)
        );
    }
}

fn bound(
    installer: &Installer<'_, FixtureAdmission>,
    module: &str,
    name: &str,
) -> ContributionBinding {
    installer
        .bindings()
        .unwrap()
        .into_iter()
        .find(|binding| {
            binding.module.name() == module && binding.contribution.name.as_str() == name
        })
        .unwrap()
}

/// The path of a command whose only route is its root.
fn path(binding: &ContributionBinding) -> Vec<String> {
    vec![binding.contribution.name.as_str().to_owned()]
}

/// Requests one operation and counts the lookups that authority lets through.
fn request(
    installer: &Installer<'_, FixtureAdmission>,
    binding: &ContributionBinding,
    lookups: &Cell<usize>,
) -> Result<(), LifecycleCode> {
    installer
        .authorize_broker(binding, &path(binding), &operation("read"))
        .and_then(|(lease, _)| {
            lease.start(|_| {
                lookups.set(lookups.get() + 1);
                Ok(())
            })
        })
        .map(|_| ())
        .map_err(|error| error.code())
}

#[test]
#[trace("FR-062-AC-10")]
fn replacing_a_module_switches_every_binding_and_invalidates_its_grants() {
    let fixture = Fixture::new();
    let contributions = || {
        Manifest::declaring(json!([
            declaration("command", "alpha"),
            declaration("command", "beta"),
            declaration("element", "template"),
        ]))
    };
    let first = fixture.publish("tool", "1.0.0", contributions());
    let second = fixture.publish("tool", "2.0.0", contributions());
    let other = fixture.publish("other", "1.0.0", Manifest::command("other"));
    let installer = fixture.installer();
    let lookups = Cell::new(0);
    let selected = || ["alpha", "beta", "template"].map(|name| bound(&installer, "tool", name));
    add(&installer, fixture.lock(&[&other]), true, &Uninterrupted).unwrap();
    add(&installer, fixture.lock(&[&first]), true, &Uninterrupted).unwrap();
    let unaffected = bound(&installer, "other", "other");
    let [old_alpha, old_beta, old_template] = selected();
    assert_eq!(old_alpha.activation, old_beta.activation);
    assert_eq!(old_alpha.activation, old_template.activation);
    assert_ne!(old_alpha.activation, unaffected.activation);
    for (grant, binding) in [
        ("old-alpha", &old_alpha),
        ("old-beta", &old_beta),
        ("other", &unaffected),
    ] {
        fixture.trust.grant(grant, binding, "read");
        assert_eq!(request(&installer, binding, &lookups), Ok(()));
    }
    assert_eq!(lookups.get(), 3);

    add(&installer, fixture.lock(&[&second]), true, &Uninterrupted).unwrap();
    let [alpha, beta, template] = selected();
    assert_eq!(alpha.activation, beta.activation);
    assert_eq!(alpha.activation, template.activation);
    assert_ne!(alpha.activation, old_alpha.activation);
    for (binding, code) in [
        (&old_alpha, LifecycleCode::ActivationStale),
        (&old_beta, LifecycleCode::ActivationStale),
        (&alpha, LifecycleCode::CapabilityDenied),
        (&beta, LifecycleCode::CapabilityDenied),
    ] {
        assert_eq!(request(&installer, binding, &lookups), Err(code));
    }
    fixture.trust.grant("alpha", &alpha, "read");
    fixture.trust.grant("template", &template, "read");
    for binding in [&beta, &template] {
        assert_eq!(
            request(&installer, binding, &lookups),
            Err(LifecycleCode::CapabilityDenied)
        );
    }
    assert_eq!(lookups.get(), 3);
    assert_eq!(request(&installer, &alpha, &lookups), Ok(()));

    assert_eq!(bound(&installer, "other", "other"), unaffected);
    assert_eq!(request(&installer, &unaffected, &lookups), Ok(()));
    assert_eq!(lookups.get(), 5);
}

#[test]
fn revoking_one_grant_denies_the_next_request_and_keeps_the_artifact_eligible() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    add(&installer, fixture.lock(&[&tool]), true, &Uninterrupted).unwrap();
    let binding = bound(&installer, "tool", "tool");
    fixture.trust.grant("session", &binding, "read");
    assert_eq!(
        installer
            .authorize_broker(&binding, &path(&binding), &operation("write"))
            .err()
            .unwrap()
            .code(),
        LifecycleCode::CapabilityDenied
    );
    let (lease, _) = installer
        .authorize_broker(&binding, &path(&binding), &operation("read"))
        .unwrap();
    let (content, pin) = lease.start(|pin| Ok(pin.content().to_owned())).unwrap();

    // The started operation still holds its artifact pin while the grant is revoked.
    fixture.trust.revoke_grant("session");
    let lookups = Cell::new(0);
    assert_eq!(
        request(&installer, &binding, &lookups),
        Err(LifecycleCode::CapabilityDenied)
    );
    assert_eq!(lookups.get(), 0);
    assert!(content.join(ENTRYPOINT).is_file());
    drop(pin);
    assert!(installer.authorize(&binding).is_ok());
}

#[test]
#[trace("FR-064-AC-3")]
fn trust_revocation_stops_waiting_starts_in_every_affected_scope() {
    let fixture = Fixture::new();
    fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    fixture.publish("profile", "1.0.0", Manifest::profile("tool"));
    let other = fixture.publish("other", "1.0.0", Manifest::command("other"));
    let catalogs = [fixture.project("left"), fixture.project("right")];
    let scopes = catalogs
        .each_ref()
        .map(|item| item.installer(&fixture.trust, &fixture.admission, &fixture.reservations));
    let mut waiting = Vec::new();
    for (catalog, installer) in catalogs.iter().zip(&scopes) {
        add(installer, catalog.resolve("profile"), true, &Uninterrupted).unwrap();
        add(installer, catalog.lock(&[&other]), true, &Uninterrupted).unwrap();
        assert_eq!(installer.bindings().unwrap().len(), 3);
        let command = bound(installer, "tool", "tool");
        fixture.trust.grant("session", &command, "read");
        waiting.push((
            installer,
            command,
            bound(installer, "profile", "development"),
        ));
    }
    let lookups = Cell::new(0);
    let spawns = Cell::new(0);
    let dispatch = |installer: &Installer<'_, FixtureAdmission>, binding| {
        installer
            .authorize(binding)
            .and_then(|lease| {
                lease.start(|_| {
                    spawns.set(spawns.get() + 1);
                    Ok(())
                })
            })
            .map(|_| ())
            .map_err(|error| error.code())
    };
    for (installer, command, dependant) in &waiting {
        assert_eq!(request(installer, command, &lookups), Ok(()));
        assert_eq!(dispatch(installer, command), Ok(()));
        assert_eq!(dispatch(installer, dependant), Ok(()));
    }
    assert_eq!((lookups.get(), spawns.get()), (2, 4));

    fixture.trust.authorize_module("tool", None);
    let denied = Err(LifecycleCode::TrustDenied);
    for (installer, command, dependant) in &waiting {
        assert_eq!(request(installer, command, &lookups), denied);
        assert_eq!(dispatch(installer, command), denied);
        assert_eq!(dispatch(installer, dependant), denied);
        let eligible = installer.bindings().unwrap();
        assert_eq!(eligible, [bound(installer, "other", "other")]);
    }
    assert_eq!((lookups.get(), spawns.get()), (2, 4));
}

#[test]
#[trace("FR-064-AC-1", "FR-064-AC-5")]
fn a_superseded_binding_reaches_no_consumer_and_no_provider() {
    let fixture = Fixture::new();
    let contributions = || {
        Manifest::declaring(json!([
            declaration("command", "run"),
            declaration("profile", "development"),
            declaration("server", "docs"),
        ]))
    };
    let first = fixture.publish("tool", "1.0.0", contributions());
    let second = fixture.publish("tool", "2.0.0", contributions());
    let installer = fixture.installer();
    let selected = || ["run", "development", "docs"].map(|name| bound(&installer, "tool", name));
    let starts = Cell::new(0);
    let consume = |binding: &ContributionBinding| {
        installer
            .authorize(binding)
            .and_then(|lease| {
                lease.start(|_| {
                    starts.set(starts.get() + 1);
                    Ok(())
                })
            })
            .map(|_| ())
            .map_err(|error| error.code())
    };
    let lookups = Cell::new(0);

    let initial = add(&installer, fixture.lock(&[&first]), true, &Uninterrupted).unwrap();
    let cached = selected();
    let [command, ..] = &cached;
    fixture.trust.grant("session", command, "read");
    assert_eq!(request(&installer, command, &lookups), Ok(()));
    for binding in &cached {
        assert_eq!(consume(binding), Ok(()));
    }
    assert_eq!((starts.get(), lookups.get()), (3, 1));

    add(&installer, fixture.lock(&[&second]), true, &Uninterrupted).unwrap();
    let current = selected();
    let stale = || {
        for (old, new) in cached.iter().zip(&current) {
            // Neither the old receipt nor the old activation alone confers use.
            let mixed = [
                old.clone(),
                ContributionBinding {
                    receipt: old.receipt,
                    ..new.clone()
                },
                ContributionBinding {
                    activation: old.activation,
                    ..new.clone()
                },
            ];
            for binding in &mixed {
                assert_eq!(consume(binding), Err(LifecycleCode::ActivationStale));
            }
        }
        assert_eq!(
            request(&installer, command, &lookups),
            Err(LifecycleCode::ActivationStale)
        );
    };
    stale();
    assert_eq!((starts.get(), lookups.get()), (3, 1));
    for binding in &current {
        assert_eq!(consume(binding), Ok(()));
    }

    // Returning to the first receipt does not revive its earlier activation.
    receipt_action(&installer, ReceiptAction::Rollback, &initial.receipts).unwrap();
    stale();
    assert_eq!((starts.get(), lookups.get()), (6, 1));
}

#[test]
#[trace("FR-115-AC-2")]
fn install_approval_covers_the_exact_dependency_closure_and_scope() {
    let fixture = Fixture::new();
    let requirement = json!([
        {"module":"fixture/tool","version":">=1.0.0"}
    ]);
    let dependant = fixture.publish_with(
        "dependant",
        "1.0.0",
        Manifest::command("dependant"),
        &requirement,
    );
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let approved_lock = fixture.lock_with_edges(&[&dependant, &tool], &["tool"]);
    let installer = fixture.installer();
    let plan = installer.plan(approved_lock.clone(), true, None).unwrap();
    let approval = plan
        .authorize(|shown| {
            let digests: Vec<_> = shown
                .lock()
                .artifacts()
                .iter()
                .map(|node| (node.identity().module.name(), &node.identity().digest))
                .collect();
            assert_eq!(
                digests,
                [("dependant", dependant.digest()), ("tool", tool.digest())]
            );
            assert!(shown.activates());
            shown.scope().scope() == &fixture.catalog.scope
        })
        .unwrap();
    assert_eq!(
        plan.authorize(|_| false).err().unwrap().code(),
        LifecycleCode::ApprovalRequired
    );

    // The same dependency release now carries another digest.
    let substituted = tool.with_symlink();
    assert_ne!(substituted.digest(), tool.digest());
    let other_digest = installer
        .plan(
            fixture.lock_with_edges(&[&dependant, &substituted], &["tool"]),
            true,
            None,
        )
        .unwrap();
    let inactive = installer.plan(approved_lock, false, None).unwrap();
    let catalog = fixture.project("project");
    let project = catalog.installer(&fixture.trust, &fixture.admission, &fixture.reservations);
    let elsewhere = project
        .plan(
            catalog.lock_with_edges(&[&dependant, &tool], &["tool"]),
            true,
            None,
        )
        .unwrap();
    for (target, plan) in [
        (&installer, &other_digest),
        (&installer, &inactive),
        (&project, &elsewhere),
        (&project, &plan),
    ] {
        assert_eq!(
            target
                .install(
                    plan,
                    &approval,
                    None,
                    ArtifactAccess::Offline,
                    &Uninterrupted
                )
                .unwrap_err()
                .code(),
            LifecycleCode::ApprovalRequired
        );
        assert!(target.list().unwrap().is_empty());
    }
    assert!(!fixture.root.join("module-lifecycle").exists());
}

#[test]
#[trace("FR-115-AC-5")]
fn receipt_plans_present_each_artifact_and_the_activation_that_ends() {
    let fixture = Fixture::new();
    let first = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let second = fixture.publish("tool", "2.0.0", Manifest::command("tool"));
    let third = fixture.publish("tool", "3.0.0", Manifest::command("tool"));
    let installer = fixture.installer();
    let install = |package, activate| -> ReceiptId {
        let publication = add(
            &installer,
            fixture.lock(&[package]),
            activate,
            &Uninterrupted,
        );
        *publication.unwrap().receipts.first().unwrap()
    };
    let inactive = install(&first, false);
    let absent = install(&third, false);
    let selected = install(&second, true);
    receipt_action(&installer, ReceiptAction::Uninstall, &[absent]).unwrap();
    let activation = bound(&installer, "tool", "tool").activation;
    let effects = |action| {
        let plan = installer
            .receipt_plan(action, &[selected, absent, inactive])
            .unwrap();
        plan.effects()
            .iter()
            .map(|effect| {
                let artifact = effect.artifact.as_ref();
                (
                    effect.receipt,
                    artifact.map(|artifact| artifact.version.to_string()),
                    effect.ends,
                )
            })
            .collect::<Vec<_>>()
    };
    let version = |value: &str| Some(value.to_owned());
    assert_eq!(
        effects(ReceiptAction::Uninstall),
        [
            (inactive, version("1.0.0"), None),
            (absent, None, None),
            (selected, version("2.0.0"), Some(activation)),
        ]
    );
    // Rollback replaces the module's activation whichever receipt holds it.
    assert_eq!(
        effects(ReceiptAction::Rollback),
        [
            (inactive, version("1.0.0"), Some(activation)),
            (absent, None, None),
            (selected, version("2.0.0"), Some(activation)),
        ]
    );
}

/// Creates one directory with the given files in the given order.
fn tree(root: &Path, members: &[(&str, &str, u32)], modified: SystemTime) -> PathBuf {
    fs::create_dir(root).unwrap();
    for (name, bytes, mode) in members {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(*mode)).unwrap();
        let file = fs::File::open(&path).unwrap();
        file.set_modified(modified).unwrap();
    }
    root.to_owned()
}

#[test]
#[trace("FR-118-AC-1")]
fn snapshot_digests_cover_paths_bytes_and_executable_flags_only() {
    let fixture = Fixture::new();
    let installer = fixture.installer();
    let digest = |directory: &Path| -> ArtifactDigest {
        installer
            .capture_link(directory, &Uninterrupted)
            .unwrap()
            .digest()
            .clone()
    };
    let at = |name: &str| fixture.root.with_file_name(name);
    let recent = SystemTime::now();
    let earlier = recent - Duration::from_secs(90);
    let base = [("a/run", "body", 0o700), ("b.txt", "text", 0o600)];
    let original = tree(&at("original"), &base, recent);
    let expected = digest(&original);

    let alias = at("alias");
    std::os::unix::fs::symlink(&original, &alias).unwrap();
    let captured = installer.capture_link(&alias, &Uninterrupted).unwrap();
    assert_eq!(captured.digest(), &expected);
    assert_eq!(captured.directory(), original.canonicalize().unwrap());
    let [run, text] = base;
    assert_eq!(
        digest(&tree(&at("reordered"), &[text, run], earlier)),
        expected
    );
    // Only the executable flag enters the digest, not the remaining permission bits.
    let readable = [("a/run", "body", 0o755), ("b.txt", "text", 0o644)];
    assert_eq!(digest(&tree(&at("readable"), &readable, recent)), expected);

    let mut digests = BTreeSet::from([expected.as_str().to_owned()]);
    for (case, members) in [
        ("path", [("a/run", "body", 0o700), ("c.txt", "text", 0o600)]),
        ("byte", [("a/run", "body", 0o700), ("b.txt", "texT", 0o600)]),
        (
            "gained",
            [("a/run", "body", 0o700), ("b.txt", "text", 0o700)],
        ),
        ("lost", [("a/run", "body", 0o600), ("b.txt", "text", 0o600)]),
    ] {
        let changed = digest(&tree(&at(case), &members, recent));
        assert!(digests.insert(changed.as_str().to_owned()), "{case}");
    }
}

#[test]
#[trace("FR-119-AC-2")]
fn listing_reports_revoked_trust_and_damaged_content_for_the_selected_receipt() {
    let fixture = Fixture::new();
    let tool = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let other = fixture.publish("other", "1.0.0", Manifest::command("other"));
    let writer = fixture.installer();
    add(&writer, fixture.lock(&[&tool]), true, &Uninterrupted).unwrap();
    let content = fixture.installed_manifest();
    let entrypoint = content.with_file_name(ENTRYPOINT);
    add(&writer, fixture.lock(&[&other]), true, &Uninterrupted).unwrap();
    let sources = [fixture.catalog.source.clone()];
    let provider = Recording {
        inner: LocalArtifacts::new(&sources),
        releases: RefCell::default(),
        opens: Cell::new(0),
    };
    let reader = Installer::new(
        InstallScope::user(&fixture.root).unwrap(),
        &provider,
        &fixture.trust,
        Some(&fixture.admission),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    let reasons = || {
        reader
            .list()
            .unwrap()
            .into_iter()
            .map(|row| {
                assert!(row.activation.is_some());
                (row.artifact.module.name().to_owned(), row.ineligible)
            })
            .collect::<Vec<_>>()
    };
    let expected = |tool| [("other".to_owned(), None), ("tool".to_owned(), tool)];
    assert_eq!(reasons(), expected(None));

    fixture.trust.authorize_module("tool", None);
    assert_eq!(reasons(), expected(Some(LifecycleCode::TrustDenied)));
    fixture.trust.authorize_module("tool", Some(TrustId(1)));
    assert_eq!(reasons(), expected(None));

    // Losing the executable flag changes the retained content as much as losing a file.
    let mode = fs::metadata(&entrypoint).unwrap().permissions();
    fs::set_permissions(&entrypoint, fs::Permissions::from_mode(0o400)).unwrap();
    assert_eq!(reasons(), expected(Some(LifecycleCode::ArtifactMismatch)));
    fs::set_permissions(&entrypoint, mode).unwrap();
    assert_eq!(reasons(), expected(None));
    fs::remove_file(&content).unwrap();
    assert_eq!(reasons(), expected(Some(LifecycleCode::ArtifactMismatch)));
    assert!(provider.releases.borrow().is_empty());
    assert_eq!(provider.opens.get(), 0);
}
