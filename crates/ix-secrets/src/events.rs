// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Credential lifecycle observations without secret values or filesystem paths (FR-207).

use ix_lifecycle::{EventSink, Transition};

use crate::{
    Backend, BackendSelection, CredentialAddress, CredentialSource, SecretsError, SecretsErrorCode,
};

/// Backend state for the current operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendState {
    /// The system keyring was selected.
    Keyring,
    /// The operator selected age storage.
    AgeSelected,
    /// Automatic selection fell back from the keyring for this reason.
    AgeFallback(SecretsErrorCode),
    /// The selected backend could not be used.
    Unavailable(SecretsErrorCode),
}

impl From<BackendSelection> for BackendState {
    fn from(selection: BackendSelection) -> Self {
        match (selection.backend(), selection.fallback()) {
            (Backend::Keyring, _) => Self::Keyring,
            (Backend::AgeFile, None) => Self::AgeSelected,
            (Backend::AgeFile, Some(code)) => Self::AgeFallback(code),
        }
    }
}

/// Age store identity within the admitted invocation root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgeStore {
    /// The shared legacy store.
    Shared,
    /// The isolated legacy store.
    Legacy,
    /// The isolated private catalog store.
    Catalog,
    /// The isolated module store.
    Module,
}

/// States confirmed at age publication boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgeStoreState {
    /// No published store exists.
    Absent,
    /// A new, complete store waits under the writer lock.
    Staged,
    /// The store or a new blob is published and confirmed.
    Published,
    /// A pending blob waits under the writer lock.
    Replacing,
    /// The write is visible, but its durability could not be confirmed.
    CommitUnconfirmed,
}

/// Confirmed change to a credential address.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryChange {
    /// The backend accepted and confirmed a write.
    Stored,
    /// The backend confirmed removal.
    Deleted,
}

/// The redacted evidence of a storage operation, including partial progress.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SecretReport {
    /// The selected backend, if the operation needed one.
    pub backend: Option<BackendState>,
    /// The last store state this operation established.
    pub store: Option<(AgeStore, AgeStoreState)>,
    /// The address and confirmed change, if any.
    pub entry: Option<(CredentialAddress, EntryChange)>,
    /// The observed source for a single credential status read.
    pub source: Option<CredentialSource>,
    /// The observed source of each reported address in a list or partial list.
    pub sources: Vec<(CredentialAddress, CredentialSource)>,
    /// The stable failure code, if the operation failed.
    pub error: Option<SecretsErrorCode>,
}

/// An observation emitted by the credential lifecycle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SecretEvent {
    /// Backend selection evidence.
    Backend(BackendState),
    /// Age store publication changed the evidenced state.
    Store(Transition<AgeStore, AgeStoreState>),
    /// A backend confirmed an entry mutation.
    Entry(CredentialAddress, EntryChange),
    /// The final, safe storage report.
    Finished(SecretReport),
}

pub(crate) struct Observation<'a> {
    sink: &'a mut dyn EventSink<SecretEvent>,
    report: SecretReport,
}

impl<'a> Observation<'a> {
    pub(crate) fn new(sink: &'a mut dyn EventSink<SecretEvent>) -> Self {
        Self {
            sink,
            report: SecretReport::default(),
        }
    }

    pub(crate) fn backend(&mut self, result: &Result<BackendSelection, SecretsError>) {
        let state = result.as_ref().map_or_else(
            |error| BackendState::Unavailable(error.code()),
            |selection| BackendState::from(*selection),
        );
        self.report.backend = Some(state);
        self.sink.emit(SecretEvent::Backend(state));
    }

    #[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
    pub(crate) fn store(&mut self, subject: AgeStore, from: AgeStoreState, to: AgeStoreState) {
        self.report.store = Some((subject, to));
        self.sink
            .emit(SecretEvent::Store(Transition::new(subject, from, to)));
    }

    #[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
    pub(crate) fn committed(
        &mut self,
        store: AgeStore,
        from: AgeStoreState,
        result: Result<(), SecretsError>,
    ) -> Result<(), SecretsError> {
        match &result {
            Ok(()) if from != AgeStoreState::Published => {
                self.store(store, from, AgeStoreState::Published);
            }
            Err(error) if error.code() == SecretsErrorCode::AgeCommitUnconfirmed => {
                self.store(store, from, AgeStoreState::CommitUnconfirmed);
            }
            _ => (),
        }
        result
    }

    pub(crate) fn entry(&mut self, address: &CredentialAddress, change: EntryChange) {
        self.report.entry = Some((address.clone(), change));
        self.sink.emit(SecretEvent::Entry(address.clone(), change));
    }

    pub(crate) fn finish<T>(mut self, result: &Result<T, SecretsError>) {
        self.report.error = result.as_ref().err().map(SecretsError::code);
        self.sink.emit(SecretEvent::Finished(self.report));
    }
}
