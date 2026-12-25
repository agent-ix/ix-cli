// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic verified-file and transaction tests against the real age backend.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use age::secrecy::ExposeSecret;
use age::x25519::Identity;
use ix_secrets::{
    AgeStores, BackendMode, CatalogAddress, CredentialSource, Declaration, DeleteStatus, LegacyId,
    SecretValue, SecretsErrorCode as Code, Session, SystemKeyring,
};
use ix_trace_rs::trace;

const NPM_IDENTITY: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/secrets.key");
const NPM_BLOB: &[u8] = include_bytes!("../../../tests/compatibility/age-fixture/core.age");
const ISOLATED: &str = "rust-state/age/legacy";

fn age(root: &Path, isolated: bool) -> Session<SystemKeyring, fn(&str) -> Option<OsString>> {
    let store = AgeStores::new(root.to_owned(), isolated.then(|| "isolated".into()));
    Session::new(BackendMode::AgeFile, SystemKeyring, store, |_| None)
}

fn declaration(id: &str) -> Declaration {
    Declaration::legacy(LegacyId::try_new(id).expect("synthetic legacy ID"), None)
        .expect("declaration")
}

fn root(tmp: &tempfile::TempDir) -> PathBuf {
    tmp.path().canonicalize().expect("canonical test root")
}

fn protected(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("fixture protection");
}

fn fixture_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).expect("synthetic fixture file");
    protected(path, 0o600);
}

fn seed_npm(root: &Path) {
    fs::create_dir_all(root.join("secrets.d")).expect("legacy layout");
    protected(root, 0o700);
    protected(&root.join("secrets.d"), 0o700);
    fixture_file(&root.join("secrets.key"), NPM_IDENTITY);
    fixture_file(&root.join("secrets.d/core.age"), NPM_BLOB);
}

fn encrypt_fixture(identity: &Identity, yaml: &[u8]) -> Vec<u8> {
    let recipient = identity.to_public();
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .expect("fixture recipient");
    let mut result = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut result)
        .expect("fixture encryption");
    writer.write_all(yaml).expect("fixture write");
    writer.finish().expect("fixture finish");
    result
}

#[test]
#[trace("FR-080-AC-1", "FR-080-AC-3")]
fn npm_format_is_readable_but_shared_age_rejects_mutations() {
    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    let secret = declaration("core.github-token");
    for subdir in ["selected", "override"] {
        let selected = root.join(subdir);
        let session = age(&selected, false);
        assert_eq!(
            session.which(&secret).expect("empty store"),
            CredentialSource::Unset
        );
        assert!(!selected.exists());
        seed_npm(&selected);
        let resolved = session
            .resolve(&secret, None)
            .expect("legacy fixture")
            .expect("fixture value");
        assert_eq!(resolved.source.as_str(), "age-file");
        assert_ne!(resolved.value.expose_secret(), "");
        assert_eq!(
            session
                .set(&secret, &SecretValue::new("fixture-replacement"), &|| false)
                .expect_err("shared set refused")
                .code(),
            Code::SharedAgeReadOnly
        );
        assert_eq!(
            session
                .delete(&secret, &|| false)
                .expect_err("shared remove refused")
                .code(),
            Code::SharedAgeReadOnly
        );
        assert_eq!(
            fs::read(selected.join("secrets.key")).expect("unchanged source identity"),
            NPM_IDENTITY
        );
        assert_eq!(
            fs::read(selected.join("secrets.d/core.age")).expect("unchanged source blob"),
            NPM_BLOB
        );
        assert!(!selected.join("rust-state").exists());
    }
}

#[test]
#[trace("FR-080-AC-2")]
fn invalid_identity_ciphertext_yaml_and_aliases_remain_typed() {
    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    seed_npm(&root);
    let secret = declaration("core.github-token");
    let key = root.join("secrets.key");
    let blob = root.join("secrets.d/core.age");
    let session = age(&root, false);
    protected(&key, 0o644);
    assert_eq!(
        session.which(&secret).expect_err("weak permissions").code(),
        Code::PermissionsDenied
    );
    assert_eq!(
        fs::metadata(&key)
            .expect("permissions")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    fs::remove_file(&key).expect("remove fixture identity");
    assert_eq!(
        session.which(&secret).expect_err("missing identity").code(),
        Code::IdentityMissing
    );
    assert!(!key.exists());
    fixture_file(&key, b"malformed-identity");
    assert_eq!(
        session.which(&secret).expect_err("invalid identity").code(),
        Code::IdentityInvalid
    );
    assert_eq!(
        fs::read(&key).expect("uncorrected identity"),
        b"malformed-identity"
    );

    let identity = Identity::generate();
    fixture_file(&key, identity.to_string().expose_secret().as_bytes());
    assert_eq!(
        session
            .which(&secret)
            .expect_err("different identity")
            .code(),
        Code::CiphertextInvalid
    );
    for yaml in [
        b"github-token: 9\n".as_slice(),
        b"github-token: first\ngithub-token: second\n",
        b"[first, second]\n",
    ] {
        let encrypted = encrypt_fixture(&identity, yaml);
        fixture_file(&blob, &encrypted);
        assert_eq!(
            session
                .which(&secret)
                .expect_err("invalid secret map")
                .code(),
            Code::CiphertextInvalid
        );
        assert_eq!(fs::read(&blob).expect("uncorrected blob"), encrypted);
    }
    let linked = root.join("duplicate.age");
    fs::hard_link(&blob, &linked).expect("fixture alias");
    assert_eq!(
        session.which(&secret).expect_err("hardlink").code(),
        Code::AgeAlias
    );
    fs::remove_file(&blob).expect("remove one alias");
    symlink(&linked, &blob).expect("fixture symlink");
    assert_eq!(
        session.which(&secret).expect_err("symlink").code(),
        Code::AgeAlias
    );
}

#[test]
#[trace("FR-081-AC-1", "FR-081-AC-3", "FR-081-AC-4")]
fn import_keeps_all_namespaces_but_creates_separate_owner_only_state() {
    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    seed_npm(&root);
    let identity: Identity = std::str::from_utf8(NPM_IDENTITY)
        .expect("fixture text")
        .trim()
        .parse()
        .expect("fixture identity");
    let other = encrypt_fixture(&identity, b"token: fixture-unregistered-value\n");
    fixture_file(&root.join("secrets.d/unregistered.age"), &other);
    let shared = age(&root, false);
    assert_eq!(
        shared
            .import_age(&|| false)
            .expect_err("explicit selection required")
            .code(),
        Code::AgeSelectionInvalid
    );
    let isolated = age(&root, true);
    let absent = declaration("core.absent");
    assert_eq!(
        isolated.delete(&absent, &|| false).expect("absent delete"),
        DeleteStatus::AlreadyAbsent
    );
    assert!(!root.join("rust-state").exists());
    isolated.import_age(&|| false).expect("isolated import");
    assert_eq!(
        isolated
            .import_age(&|| false)
            .expect_err("cannot overwrite initialized store")
            .code(),
        Code::AgeDestinationOccupied
    );
    let imported = declaration("unregistered.token");
    assert_eq!(
        isolated
            .resolve(&imported, None)
            .expect("lookup")
            .expect("present")
            .value
            .expose_secret(),
        "fixture-unregistered-value"
    );
    for (file, original) in [
        ("secrets.key", NPM_IDENTITY),
        ("secrets.d/core.age", NPM_BLOB),
        ("secrets.d/unregistered.age", other.as_slice()),
    ] {
        assert_eq!(
            fs::read(root.join(file)).expect("unchanged legacy material"),
            original
        );
        assert_ne!(
            fs::read(root.join(ISOLATED).join(file)).expect("fresh isolated material"),
            original
        );
        assert_eq!(
            fs::metadata(root.join(ISOLATED).join(file))
                .expect("private file")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert_eq!(
        fs::metadata(root.join(ISOLATED).join("secrets.d"))
            .expect("private directory")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        isolated
            .delete(&imported, &|| false)
            .expect("delete last value"),
        DeleteStatus::Deleted
    );
    assert!(
        !root
            .join(ISOLATED)
            .join("secrets.d/unregistered.age")
            .exists()
    );
    assert!(root.join(ISOLATED).join("secrets.key").exists());
}

#[test]
#[trace("FR-083-AC-2")]
fn legacy_import_cannot_populate_the_isolated_catalog_store() {
    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    seed_npm(&root);
    let isolated = age(&root, true);
    isolated.import_age(&|| false).expect("isolated import");
    let catalog = Declaration::catalog(
        CatalogAddress::for_verified_source(
            &root,
            "test-source",
            "test-publisher",
            "https://example.test/index.json",
            "core/github-token",
        )
        .expect("catalog address"),
    );
    assert!(
        isolated
            .resolve(&catalog, None)
            .expect("catalog not imported")
            .is_none()
    );
    isolated
        .set(&catalog, &SecretValue::new("fixture-catalog"), &|| false)
        .expect("separate catalog store");
    assert!(
        root.join("rust-state/age/catalog/secrets.d/catalog.age")
            .is_file()
    );
    assert!(
        age(&root, false)
            .resolve(&catalog, None)
            .expect("shared catalog lookup")
            .is_none()
    );
}

#[test]
#[trace("FR-081-AC-1", "FR-081-AC-2", "FR-081-AC-3")]
fn refused_initial_publication_leaves_recoverable_private_staging() {
    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    seed_npm(&root);
    let session = age(&root, true);
    let staged = root.join("rust-state/age/.legacy-stage/secrets.d/core.age");
    let fail_at_publish = || staged.is_file();
    assert_eq!(
        session
            .set(
                &declaration("core.token"),
                &SecretValue::new("fixture-first"),
                &fail_at_publish
            )
            .expect_err("interrupted first write")
            .code(),
        Code::AgeInterrupted
    );
    assert!(!root.join(ISOLATED).exists());
    assert_eq!(
        session
            .which(&declaration("core.token"))
            .expect("unpublished stage is ineligible"),
        CredentialSource::Unset
    );

    let blob = root.join("secrets.d/core.age");
    fixture_file(&blob, b"corrupt encrypted fixture");
    assert_eq!(
        session
            .import_age(&|| false)
            .expect_err("corrupt import")
            .code(),
        Code::CiphertextInvalid
    );
    assert!(!root.join(ISOLATED).exists());
    assert_eq!(
        fs::read(&blob).expect("preserved corrupt source"),
        b"corrupt encrypted fixture"
    );
    fixture_file(&blob, NPM_BLOB);
    session
        .import_age(&|| false)
        .expect("retry can recover abandoned stage");
    assert!(root.join(ISOLATED).join("secrets.key").exists());
    assert!(!staged.exists());
    let aliased = age(&root.join(ISOLATED), true);
    assert_eq!(
        aliased
            .preflight_set(&declaration("core.token"))
            .expect_err("isolated path as user root")
            .code(),
        Code::AgeAlias
    );
}

#[test]
#[trace("FR-081-AC-3")]
fn an_observed_legacy_write_refuses_import_before_publication() {
    use std::cell::Cell;

    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    seed_npm(&root);
    let identity: Identity = std::str::from_utf8(NPM_IDENTITY)
        .expect("fixture text")
        .trim()
        .parse()
        .expect("fixture identity");
    let updated_blob = encrypt_fixture(&identity, b"github-token: fixture-updated-by-npm\n");
    let source = root.join("secrets.d/core.age");
    let staged = root.join("rust-state/age/.legacy-stage/secrets.d/core.age");
    let updated = Cell::new(false);
    let simulate_legacy_write = || {
        if staged.is_file() && !updated.replace(true) {
            fixture_file(&source, &updated_blob);
        }
        false
    };
    let session = age(&root, true);
    assert_eq!(
        session
            .import_age(&simulate_legacy_write)
            .expect_err("source changed during validation")
            .code(),
        Code::AgeSourceChanged
    );
    assert!(updated.get());
    assert_eq!(fs::read(&source).expect("source bytes"), updated_blob);
    assert!(!root.join(ISOLATED).exists());
    session.import_age(&|| false).expect("quiescent retry");
    assert_eq!(
        session
            .resolve(&declaration("core.github-token"), None)
            .expect("lookup")
            .expect("newly imported value")
            .value
            .expose_secret(),
        "fixture-updated-by-npm"
    );
}

#[test]
#[trace("FR-081-AC-2")]
fn a_busy_store_refuses_then_recovers_when_the_writer_releases() {
    use rustix::fs::{self as sys, FlockOperation, Mode, OFlags};

    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    let parent = root.join("rust-state/age");
    fs::create_dir_all(&parent).expect("fixture state parent");
    protected(&root.join("rust-state"), 0o700);
    protected(&parent, 0o700);
    let lock = sys::open(
        parent.join(".legacy.lock"),
        OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .expect("fixture lock");
    sys::flock(&lock, FlockOperation::LockExclusive).expect("held by another open description");
    let session = age(&root, true);
    let declaration = declaration("core.token");
    let value = SecretValue::new("fixture-locked-value");
    assert_eq!(
        session
            .set(&declaration, &value, &|| false)
            .expect_err("bounded wait")
            .code(),
        Code::AgeBusy
    );
    assert!(!root.join(ISOLATED).exists());
    drop(lock);
    session
        .set(&declaration, &value, &|| false)
        .expect("write allowed after release");
    assert_eq!(
        session
            .which(&declaration)
            .expect("published credentials")
            .as_str(),
        "age-file"
    );
}

#[test]
#[trace("FR-081-AC-2")]
fn a_new_namespace_cannot_exceed_the_persisted_inventory_limit() {
    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    let session = age(&root, true);
    let existing = declaration("core.token");
    let value = SecretValue::new("fixture-kept");
    session
        .set(&existing, &value, &|| false)
        .expect("initial store");
    let blobs = root.join(ISOLATED).join("secrets.d");
    let ciphertext = fs::read(blobs.join("core.age")).expect("synthetic blob");
    for index in 0..1023 {
        fixture_file(&blobs.join(format!("fixture-{index}.age")), &ciphertext);
    }
    let extra = declaration("extra.token");
    assert_eq!(
        session
            .set(&extra, &value, &|| false)
            .expect_err("namespace limit reached")
            .code(),
        Code::AgeLimit
    );
    assert!(!blobs.join("extra.age").exists());
    assert_eq!(
        session.which(&existing).expect("preserved store").as_str(),
        "age-file"
    );
}

#[test]
#[trace("FR-081-AC-2", "FR-081-AC-4")]
fn simultaneous_first_writes_and_edits_preserve_all_entries() {
    let tmp = tempfile::tempdir().expect("temporary area");
    let root = root(&tmp);
    for ids in [["core.first", "core.second"], ["core.third", "core.fourth"]] {
        let barrier = Arc::new(Barrier::new(2));
        std::thread::scope(|scope| {
            for id in ids {
                let barrier = Arc::clone(&barrier);
                let root = &root;
                scope.spawn(move || {
                    let session = age(root, true);
                    barrier.wait();
                    session
                        .set(&declaration(id), &SecretValue::new(id), &|| false)
                        .expect("serialized write");
                });
            }
        });
    }
    let session = age(&root, true);
    for id in ["core.first", "core.second", "core.third", "core.fourth"] {
        assert_eq!(
            session
                .resolve(&declaration(id), None)
                .expect("lookup")
                .expect("retained entry")
                .value
                .expose_secret(),
            id
        );
    }
    assert_eq!(
        fs::read_dir(root.join(ISOLATED))
            .expect("published directory")
            .count(),
        2
    );
}
