// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic tests for invocation policy and scoped storage addressing.

#![allow(clippy::expect_used)]

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::rc::Rc;

use ix_secrets::{
    AgeStores, Backend, BackendMode, CatalogAddress, CredentialAddress, CredentialSource,
    Declaration, DeleteStatus, Keyring, LegacyId, Presence, SecretValue, SecretsError,
    SecretsErrorCode as Code, Session,
};
use ix_trace_rs::trace;

#[derive(Clone, Default)]
struct FakeKeyring(Rc<KeyringState>);

#[derive(Default)]
struct KeyringState {
    probes: Cell<usize>,
    operations: Cell<usize>,
    probe_failure: Cell<Option<Code>>,
    operation_failure: Cell<Option<Code>>,
    entries: RefCell<Vec<(CredentialAddress, SecretValue)>>,
}

impl FakeKeyring {
    fn operation(&self) -> Result<(), SecretsError> {
        self.0.operations.set(self.0.operations.get() + 1);
        self.0
            .operation_failure
            .get()
            .map_or(Ok(()), |code| Err(code.into()))
    }
}

impl Keyring for FakeKeyring {
    fn probe(&self) -> Result<(), SecretsError> {
        self.0.probes.set(self.0.probes.get() + 1);
        self.0
            .probe_failure
            .get()
            .map_or(Ok(()), |code| Err(code.into()))
    }

    fn get(&self, address: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        self.operation()?;
        Ok(self
            .0
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.0 == address)
            .map(|entry| entry.1.clone()))
    }

    fn status(&self, address: &CredentialAddress) -> Result<Presence, SecretsError> {
        Ok(if self.get(address)?.is_some() {
            Presence::Present
        } else {
            Presence::Absent
        })
    }

    fn set(&self, address: &CredentialAddress, value: &SecretValue) -> Result<(), SecretsError> {
        self.operation()?;
        let mut entries = self.0.entries.borrow_mut();
        entries.retain(|entry| &entry.0 != address);
        entries.push((address.clone(), value.clone()));
        Ok(())
    }

    fn delete(&self, address: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        self.operation()?;
        let mut entries = self.0.entries.borrow_mut();
        let before = entries.len();
        entries.retain(|entry| &entry.0 != address);
        Ok(if before == entries.len() {
            DeleteStatus::AlreadyAbsent
        } else {
            DeleteStatus::Deleted
        })
    }
}

fn legacy() -> Declaration {
    Declaration::legacy(
        LegacyId::try_new("core.github-token").expect("legacy ID"),
        Some("IX_FIXTURE"),
    )
    .expect("declaration")
}

#[test]
#[trace("FR-067-AC-5", "FR-082-AC-2")]
fn a_replacement_is_stored_under_an_override_that_still_ranks_first() {
    let tmp = tempfile::tempdir().expect("isolated directory");
    let keyring = FakeKeyring::default();
    let session = Session::new(
        BackendMode::Keyring,
        keyring.clone(),
        AgeStores::new(tmp.path().join("absent"), None, None),
        |_: &str| Some("fixture-environment-sentinel".into()),
    );
    let value = SecretValue::new("fixture-replacement-sentinel");
    assert_eq!(
        session
            .set(&legacy(), &value, &|| false)
            .err()
            .map(|error| error.code()),
        Some(Code::EnvironmentOverride)
    );
    assert_eq!(
        session
            .replace(&legacy(), &SecretValue::new(""), &|| false)
            .err()
            .map(|error| error.code()),
        Some(Code::EmptyValue)
    );
    assert!(keyring.0.entries.borrow().is_empty());
    session
        .replace(&legacy(), &value, &|| false)
        .expect("stored");
    let stored = keyring.0.entries.borrow();
    assert_eq!(
        stored
            .iter()
            .map(|entry| entry.1.expose_secret())
            .collect::<Vec<_>>(),
        ["fixture-replacement-sentinel"]
    );
    assert_eq!(
        session.which(&legacy()).expect("source"),
        CredentialSource::Environment
    );
}

#[test]
#[trace("FR-078-AC-1", "FR-078-AC-5")]
fn overrides_resolve_without_a_backend_call() {
    let tmp = tempfile::tempdir().expect("isolated directory");
    let keyring = FakeKeyring::default();
    let age = AgeStores::new(tmp.path().join("absent"), Some("invalid".into()), None);
    let read_count = Cell::new(0);
    let session = Session::new(BackendMode::Auto, keyring.clone(), age, |name: &str| {
        assert_eq!(name, "IX_FIXTURE");
        read_count.set(read_count.get() + 1);
        Some(" fixture-environment-sentinel ".into())
    });
    let explicit = session
        .resolve(
            &legacy(),
            Some(SecretValue::new("fixture-explicit-sentinel")),
        )
        .expect("explicit")
        .expect("present");
    assert_eq!(explicit.source, CredentialSource::Explicit);
    assert_eq!(explicit.value.expose_secret(), "fixture-explicit-sentinel");
    assert_eq!(read_count.get(), 0);
    assert!(!format!("{explicit:?}").contains("fixture-explicit-sentinel"));
    let resolved = session
        .resolve(&legacy(), None)
        .expect("environment")
        .expect("present");
    assert_eq!(resolved.source, CredentialSource::Environment);
    assert_eq!(
        resolved.value.expose_secret(),
        " fixture-environment-sentinel "
    );
    assert_eq!(
        session.which(&legacy()).expect("source"),
        CredentialSource::Environment
    );
    assert!(!format!("{resolved:?}").contains("fixture-environment-sentinel"));
    assert_eq!(keyring.0.probes.get(), 0);
    assert_eq!(keyring.0.operations.get(), 0);
    assert!(!tmp.path().join("absent").exists());
}

#[test]
#[trace("FR-078-AC-1", "FR-078-AC-2", "FR-078-AC-3", "FR-079-AC-2")]
fn locked_selected_keyring_stays_selected_and_recovers_in_a_new_session() {
    let tmp = tempfile::tempdir().expect("isolated directory");
    let keyring = FakeKeyring::default();
    let age = || AgeStores::new(tmp.path().join("absent"), Some("isolated".into()), None);
    let session = Session::new(BackendMode::Auto, keyring.clone(), age(), |_: &str| {
        Some(" \t ".into())
    });
    let declaration = legacy();
    assert_eq!(
        session.which(&declaration).expect("initial miss"),
        CredentialSource::Unset
    );
    session
        .set(&declaration, &SecretValue::new("fixture-kept"), &|| false)
        .expect("stored value");
    keyring.0.operation_failure.set(Some(Code::KeyringLocked));
    assert_eq!(
        session
            .resolve(&declaration, None)
            .expect_err("locked store")
            .code(),
        Code::KeyringLocked
    );
    keyring.0.operation_failure.set(Some(Code::KeyringFailed));
    assert_eq!(
        session
            .which(&declaration)
            .expect_err("read failure")
            .code(),
        Code::KeyringFailed
    );
    assert_eq!(
        session
            .selected_backend()
            .expect("fixed selection")
            .backend(),
        Backend::Keyring
    );
    assert_eq!(keyring.0.probes.get(), 1);
    assert!(!tmp.path().join("absent").exists());
    keyring.0.operation_failure.set(None);
    let restored = Session::new(BackendMode::Keyring, keyring.clone(), age(), |_: &str| None);
    assert_eq!(
        restored
            .resolve(&declaration, None)
            .expect("unlocked")
            .expect("present")
            .value
            .expose_secret(),
        "fixture-kept"
    );
    assert_eq!(
        restored.delete(&declaration, &|| false).expect("deleted"),
        DeleteStatus::Deleted
    );
    assert_eq!(
        restored
            .delete(&declaration, &|| false)
            .expect("idempotent"),
        DeleteStatus::AlreadyAbsent
    );
    assert_eq!(keyring.0.probes.get(), 2);
}

#[test]
#[trace("FR-078-AC-2", "FR-078-AC-5", "FR-080-AC-3", "FR-081-AC-1")]
fn initial_probe_fallback_preserves_the_reason_and_shared_authority() {
    let tmp = tempfile::tempdir().expect("isolated directory");
    let keyring = FakeKeyring::default();
    keyring.0.probe_failure.set(Some(Code::KeyringUnavailable));
    let age = || AgeStores::new(tmp.path().join("absent"), None, None);
    let fallback = Session::new(BackendMode::Auto, keyring.clone(), age(), |_: &str| None);
    let selected = fallback.selected_backend().expect("age fallback");
    assert_eq!(selected.backend(), Backend::AgeFile);
    assert_eq!(selected.fallback(), Some(Code::KeyringUnavailable));
    assert_eq!(
        fallback
            .preflight_set(&legacy())
            .expect_err("read-only fallback")
            .code(),
        Code::SharedAgeReadOnly
    );
    let pinned_keyring = Session::new(BackendMode::Keyring, keyring.clone(), age(), |_: &str| None);
    assert_eq!(
        pinned_keyring
            .selected_backend()
            .expect_err("pinned unavailable")
            .code(),
        Code::KeyringUnavailable
    );
    let pinned_age = Session::new(BackendMode::AgeFile, keyring.clone(), age(), |_: &str| None);
    assert_eq!(
        pinned_age
            .selected_backend()
            .expect("pinned age")
            .fallback(),
        None
    );
    assert_eq!(keyring.0.probes.get(), 2);
    assert_eq!(keyring.0.operations.get(), 0);
    assert!(!tmp.path().join("absent").exists());
    let invalid = AgeStores::new(tmp.path().join("absent"), Some("invalid".into()), None);
    assert_eq!(
        invalid.selection().expect_err("invalid selector").code(),
        Code::AgeSelectionInvalid
    );
}

#[test]
#[trace("FR-078-AC-1", "FR-078-AC-7", "FR-078-AC-8")]
fn a_failed_initial_selection_is_reused_after_keyring_recovery() {
    let tmp = tempfile::tempdir().expect("isolated directory");
    let root = tmp.path().join("absent");
    let declaration = legacy();
    let value = SecretValue::new("fixture-value");
    for (mode, first_failure) in [
        (BackendMode::Auto, Code::AgeSelectionInvalid),
        (BackendMode::Keyring, Code::KeyringLocked),
    ] {
        let keyring = FakeKeyring::default();
        let age = || AgeStores::new(root.clone(), Some("invalid".into()), None);
        keyring.0.probe_failure.set(Some(Code::KeyringLocked));
        let session = Session::new(mode, keyring.clone(), age(), |_: &str| None);

        assert_eq!(
            session
                .which(&declaration)
                .expect_err("first failure")
                .code(),
            first_failure,
        );
        keyring.0.probe_failure.set(None);

        let explicit = session
            .resolve(&declaration, Some(value.clone()))
            .expect("explicit override bypasses the recorded failure")
            .expect("present");
        assert_eq!(explicit.source, CredentialSource::Explicit);

        for error in [
            session.resolve(&declaration, None).expect_err("read"),
            session
                .preflight_write(&declaration)
                .expect_err("preflight"),
            session
                .set(&declaration, &value, &|| false)
                .expect_err("set"),
            session.delete(&declaration, &|| false).expect_err("delete"),
        ] {
            assert_eq!(error.code(), first_failure);
        }
        assert_eq!(keyring.0.probes.get(), 1);
        assert_eq!(keyring.0.operations.get(), 0);

        let new_session = Session::new(mode, keyring.clone(), age(), |_: &str| None);
        assert_eq!(
            new_session
                .selected_backend()
                .expect("recovered keyring")
                .backend(),
            Backend::Keyring,
        );
        assert_eq!(keyring.0.probes.get(), 2);
    }
    assert!(!root.exists());
}

#[test]
#[trace("FR-080-AC-3", "FR-080-AC-5")]
fn shared_age_refuses_all_mutations_before_consulting_the_operation() {
    let tmp = tempfile::tempdir().expect("isolated directory");
    let root = tmp.path().join("absent");
    let declaration = legacy();
    let value = SecretValue::new("fixture-value");
    for selector in [None, Some(OsString::new())] {
        for (mode, probes) in [(BackendMode::AgeFile, 0), (BackendMode::Auto, 1)] {
            let keyring = FakeKeyring::default();
            keyring.0.probe_failure.set(Some(Code::KeyringUnavailable));
            let age = AgeStores::new(root.clone(), selector.clone(), None);
            let session = Session::new(mode, keyring.clone(), age, |_: &str| None);
            let cancellation_checks = Cell::new(0);
            let cancelled = || {
                cancellation_checks.set(cancellation_checks.get() + 1);
                true
            };

            assert_eq!(
                session
                    .import_age(&cancelled)
                    .expect_err("shared import")
                    .code(),
                Code::AgeSelectionInvalid,
            );
            assert_eq!(keyring.0.probes.get(), 0);
            for error in [
                session
                    .preflight_write(&declaration)
                    .expect_err("preflight"),
                session
                    .set(&declaration, &value, &cancelled)
                    .expect_err("set"),
                session
                    .delete(&declaration, &cancelled)
                    .expect_err("delete"),
            ] {
                assert_eq!(error.code(), Code::SharedAgeReadOnly);
            }
            assert_eq!(cancellation_checks.get(), 0);
            assert_eq!(keyring.0.probes.get(), probes);
            assert_eq!(keyring.0.operations.get(), 0);
            assert!(!root.exists());
        }
    }
}

#[cfg(unix)]
#[test]
#[trace("FR-078-AC-1", "FR-078-AC-5")]
fn invalid_environment_encoding_is_a_redacted_error_before_backend_access() {
    use std::os::unix::ffi::OsStringExt;

    let tmp = tempfile::tempdir().expect("isolated directory");
    let keyring = FakeKeyring::default();
    let age = AgeStores::new(tmp.path().join("absent"), None, None);
    let session = Session::new(BackendMode::Auto, keyring.clone(), age, |_: &str| {
        let mut value = b"fixture-invalid-sentinel".to_vec();
        value.push(0xff);
        Some(OsString::from_vec(value))
    });
    let error = session
        .resolve(&legacy(), None)
        .expect_err("invalid encoding");
    assert_eq!(error.code(), Code::EnvironmentInvalid);
    assert!(!error.to_string().contains("fixture-invalid-sentinel"));
    assert_eq!(keyring.0.probes.get(), 0);
    assert_eq!(keyring.0.operations.get(), 0);
}

#[test]
#[trace("FR-083-AC-4")]
fn storage_address_uses_every_registered_source_component() {
    let tmp = tempfile::tempdir().expect("isolated directory");
    let keyring = FakeKeyring::default();
    let age = AgeStores::new(tmp.path().join("absent"), None, None);
    let session = Session::new(BackendMode::Keyring, keyring, age, |_: &str| {
        Some("fixture-env".into())
    });
    let root = tmp.path();
    let other_root = root.join("other-user");
    let source = "test-source";
    let publisher = "test-publisher";
    let endpoint = "https://example.test:8443/catalog.json";
    let reference = "fixture/token";
    let declare =
        |root: &std::path::Path, source: &str, publisher: &str, endpoint: &str, reference: &str| {
            Declaration::catalog(
                CatalogAddress::for_verified_source(root, source, publisher, endpoint, reference)
                    .expect("catalog address"),
            )
        };
    let original = declare(root, source, publisher, endpoint, reference);
    session
        .set(
            &original,
            &SecretValue::new("fixture-catalog-value"),
            &|| false,
        )
        .expect("store catalog token");
    assert_eq!(
        session
            .resolve(&original, None)
            .expect("approved lookup")
            .expect("stored value")
            .value
            .expose_secret(),
        "fixture-catalog-value"
    );
    for other in [
        declare(&other_root, source, publisher, endpoint, reference),
        declare(root, "changed-source", publisher, endpoint, reference),
        declare(root, source, "changed-publisher", endpoint, reference),
        declare(
            root,
            source,
            publisher,
            "https://example.test:8443/other.json",
            reference,
        ),
        declare(
            root,
            source,
            publisher,
            "https://example.test:8444/catalog.json",
            reference,
        ),
        declare(root, source, publisher, endpoint, "fixture/other"),
        Declaration::legacy(LegacyId::try_new("fixture.token").expect("legacy ID"), None)
            .expect("declaration"),
    ] {
        assert!(
            session
                .resolve(&other, None)
                .expect("distinct lookup")
                .is_none()
        );
    }
    assert_eq!(
        session
            .resolve(&original, Some(SecretValue::new("fixture-explicit")))
            .expect_err("stored values required")
            .code(),
        Code::IdInvalid
    );
}
