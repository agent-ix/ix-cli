// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! FR-207 event publication through credential sessions.

use std::cell::RefCell;

use ix_lifecycle::EventSink;
use ix_secrets::{
    AgeStores, Backend, BackendMode, BackendState, CredentialAddress, CredentialSource,
    Declaration, DeleteStatus, EntryChange, Keyring, LegacyId, Presence, SecretEvent, SecretReport,
    SecretValue, SecretsError, SecretsErrorCode, Session,
};
use ix_trace_rs::trace;

const CANARY: &str = "synthetic-lifecycle-credential";

#[derive(Default)]
struct MemoryKeyring(RefCell<Option<SecretValue>>);

impl Keyring for MemoryKeyring {
    fn probe(&self) -> Result<(), SecretsError> {
        Ok(())
    }

    fn get(&self, _: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        Ok(self
            .0
            .borrow()
            .as_ref()
            .map(|value| SecretValue::new(value.expose_secret())))
    }

    fn status(&self, _: &CredentialAddress) -> Result<Presence, SecretsError> {
        Ok(if self.0.borrow().is_some() {
            Presence::Present
        } else {
            Presence::Absent
        })
    }

    fn set(&self, _: &CredentialAddress, value: &SecretValue) -> Result<(), SecretsError> {
        self.0
            .replace(Some(SecretValue::new(value.expose_secret())));
        Ok(())
    }

    fn delete(&self, _: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        Ok(if self.0.take().is_some() {
            DeleteStatus::Deleted
        } else {
            DeleteStatus::AlreadyAbsent
        })
    }
}

#[test]
#[trace("FR-207-AC-2", "FR-207-AC-3", "FR-207-AC-4", "FR-207-AC-5")]
fn lifecycle_keyring_reports_metadata_and_ignores_closed_sink()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let declaration = Declaration::legacy(LegacyId::try_new("core.fixture")?, None)?;
    let address = declaration.address();
    let run = |sink: &mut dyn EventSink<SecretEvent>| -> Result<_, SecretsError> {
        let session = Session::new(
            BackendMode::Keyring,
            MemoryKeyring::default(),
            AgeStores::new(tmp.path().to_owned(), None),
            |_| None,
        );
        session.set_observed(&declaration, &SecretValue::new(CANARY), &|| false, sink)?;
        let stored = session
            .resolve(&declaration, None)?
            .is_some_and(|entry| entry.value.expose_secret() == CANARY);
        assert_eq!(
            session.which_observed(&declaration, sink)?,
            CredentialSource::Stored(Backend::Keyring)
        );
        let failed = session
            .delete_observed(&declaration, &|| true, sink)
            .err()
            .map(|error| error.code());
        let after_failed = session.which(&declaration)?;
        let deleted = session.delete_observed(&declaration, &|| false, sink)?;
        let absent = session.which(&declaration)?;
        Ok((stored, failed, after_failed, deleted, absent))
    };
    let mut events = Vec::new();
    let result = run(&mut |event| events.push(event))?;
    assert_eq!(
        result,
        (
            true,
            Some(SecretsErrorCode::Interrupted),
            CredentialSource::Stored(Backend::Keyring),
            DeleteStatus::Deleted,
            CredentialSource::Unset,
        )
    );
    let finish_change = |change| {
        SecretEvent::Finished(SecretReport {
            backend: Some(BackendState::Keyring),
            entry: Some((address.clone(), change)),
            ..SecretReport::default()
        })
    };
    let keyring = SecretEvent::Backend(BackendState::Keyring);
    assert_eq!(
        events,
        [
            keyring.clone(),
            SecretEvent::Entry(address.clone(), EntryChange::Stored),
            finish_change(EntryChange::Stored),
            SecretEvent::Finished(SecretReport {
                source: Some(CredentialSource::Stored(Backend::Keyring)),
                ..SecretReport::default()
            }),
            keyring.clone(),
            SecretEvent::Finished(SecretReport {
                backend: Some(BackendState::Keyring),
                error: Some(SecretsErrorCode::Interrupted),
                ..SecretReport::default()
            }),
            keyring,
            SecretEvent::Entry(address.clone(), EntryChange::Deleted),
            finish_change(EntryChange::Deleted),
        ]
    );
    assert!(!format!("{events:?}").contains(CANARY));
    let (sender, receiver) = std::sync::mpsc::channel();
    drop(receiver);
    let mut failures = 0;
    assert_eq!(
        run(&mut |event| {
            if sender.send(event).is_err() {
                failures += 1;
            }
        })?,
        result
    );
    assert_eq!(failures, events.len());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[trace("FR-207-AC-2", "FR-207-AC-4")]
fn lifecycle_age_evidences_staging_and_replacement_before_publication()
-> Result<(), Box<dyn std::error::Error>> {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use ix_lifecycle::Transition;
    use ix_secrets::{AgeStore, AgeStoreState};

    let tmp = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let root = tmp.path().canonicalize()?;
    let store = root.join("rust-state/age");
    let staged = store.join(".legacy-stage/secrets.d/core.age");
    let pending = store.join("legacy/secrets.d/.write");
    let published = store.join("legacy/secrets.d/core.age");
    let declaration = Declaration::legacy(LegacyId::try_new("core.fixture")?, None)?;
    let session = Session::new(
        BackendMode::AgeFile,
        MemoryKeyring::default(),
        AgeStores::new(root, Some("isolated".into())),
        |_| None,
    );
    let value = SecretValue::new(CANARY);
    let map = |from, to| SecretEvent::Store(Transition::new(AgeStore::Legacy, from, to));
    let mut events = Vec::new();
    let result = session.set_observed(&declaration, &value, &|| staged.is_file(), &mut |event| {
        events.push(event);
    });
    assert_eq!(
        result.err().map(|error| error.code()),
        Some(SecretsErrorCode::AgeInterrupted)
    );
    assert!(staged.is_file());
    assert!(!published.exists());
    assert_eq!(
        events,
        [
            SecretEvent::Backend(BackendState::AgeSelected),
            map(AgeStoreState::Absent, AgeStoreState::Staged),
            SecretEvent::Finished(SecretReport {
                backend: Some(BackendState::AgeSelected),
                store: Some((AgeStore::Legacy, AgeStoreState::Staged)),
                error: Some(SecretsErrorCode::AgeInterrupted),
                ..SecretReport::default()
            }),
        ]
    );
    for (before, staged_state, staged_path) in [
        (AgeStoreState::Absent, AgeStoreState::Staged, &staged),
        (AgeStoreState::Published, AgeStoreState::Replacing, &pending),
    ] {
        events.clear();
        session.set_observed(&declaration, &value, &|| false, &mut |event| {
            if event == map(before, staged_state) {
                assert!(staged_path.is_file());
            }
            if event == map(staged_state, AgeStoreState::Published) {
                assert!(!staged_path.exists());
                assert!(published.is_file());
            }
            events.push(event);
        })?;
        let address = declaration.address().clone();
        assert_eq!(
            events,
            [
                SecretEvent::Backend(BackendState::AgeSelected),
                map(before, staged_state),
                map(staged_state, AgeStoreState::Published),
                SecretEvent::Entry(address.clone(), EntryChange::Stored),
                SecretEvent::Finished(SecretReport {
                    backend: Some(BackendState::AgeSelected),
                    store: Some((AgeStore::Legacy, AgeStoreState::Published)),
                    entry: Some((address, EntryChange::Stored)),
                    ..SecretReport::default()
                }),
            ]
        );
        assert!(!format!("{events:?}").contains(CANARY));
    }
    Ok(())
}
