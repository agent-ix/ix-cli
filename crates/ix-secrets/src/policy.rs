// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Pure decisions for backend selection, age mutation and catalog authorization.

/// Requested backend mode supplied by the settings owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendMode {
    /// Probe the keyring before falling back to age.
    Auto,
    /// Use only the operating-system keyring.
    Keyring,
    /// Use only the selected age store.
    AgeFile,
}

/// The recorded backend choice for one invocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendPlan<E> {
    /// The keyring passed its initial probe.
    Keyring,
    /// The selected age store passed validation.
    AgeFile {
        /// The original keyring probe error when auto fell back to age.
        fallback: Option<E>,
    },
}

/// Returns the recorded decision or evaluates the initial configured mode.
///
/// The closures supply observations only when the policy needs them. A recorded
/// decision can include a failure and short-circuits both observations.
///
/// # Errors
/// Returns the pinned keyring error or an age selection validation error.
pub fn select_backend<E>(
    recorded: Option<Result<BackendPlan<E>, E>>,
    mode: BackendMode,
    keyring_probe: impl FnOnce() -> Result<(), E>,
    validate_age: impl FnOnce() -> Result<(), E>,
) -> Result<BackendPlan<E>, E> {
    if let Some(decision) = recorded {
        return decision;
    }
    let fallback = match mode {
        BackendMode::Keyring => return keyring_probe().map(|()| BackendPlan::Keyring),
        BackendMode::AgeFile => None,
        BackendMode::Auto => match keyring_probe() {
            Ok(()) => return Ok(BackendPlan::Keyring),
            Err(error) => Some(error),
        },
    };
    validate_age().map(|()| BackendPlan::AgeFile { fallback })
}

/// The authority selected for age operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgeSelection {
    /// The shared npm store. Its [`SharedWriter`] has write access.
    Shared,
    /// The operator-selected Rust store, with write access.
    Isolated,
}

/// The program that may write the shared store of a user root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SharedWriter {
    /// The npm entrypoint. Rust only reads the store.
    Npm,
    /// This host, after the operator's takeover.
    Rust,
}

/// The kind of requested age mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgeMutation {
    /// Preflights, changes or removes an entry in the selected store.
    Entry,
    /// Publishes a validated snapshot from legacy age into isolated age.
    Import,
}

/// Why the selected age authority cannot be used for a mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgeWriteRefusal {
    /// The shared npm store is read-only for Rust entry operations.
    SharedReadOnly,
    /// The import request requires explicit isolated selection.
    IsolatedSelectionRequired,
}

/// Authorizes the requested mutation before any credential storage operation.
///
/// The `writer` of the shared store does not affect an isolated selection or an import.
///
/// # Errors
/// Returns the refusal appropriate to the requested operation on shared age.
pub const fn authorize_age_write(
    selection: AgeSelection,
    writer: SharedWriter,
    mutation: AgeMutation,
) -> Result<(), AgeWriteRefusal> {
    match (selection, mutation, writer) {
        (AgeSelection::Isolated, _, _)
        | (AgeSelection::Shared, AgeMutation::Entry, SharedWriter::Rust) => Ok(()),
        (AgeSelection::Shared, AgeMutation::Entry, SharedWriter::Npm) => {
            Err(AgeWriteRefusal::SharedReadOnly)
        }
        (AgeSelection::Shared, AgeMutation::Import, _) => {
            Err(AgeWriteRefusal::IsolatedSelectionRequired)
        }
    }
}

/// Tests whether a catalog lookup matches the current user registration.
///
/// The caller supplies the source read from the selected user's registry and
/// its reference only for the private HTTPS kind. Equality is the owning
/// catalog types' exact equality for registered source and reference.
#[must_use]
pub fn authorizes_catalog<S: Eq, R: Eq>(
    requested: &S,
    registered: Option<&S>,
    requested_reference: &R,
    registered_private_reference: Option<&R>,
) -> bool {
    registered == Some(requested) && registered_private_reference == Some(requested_reference)
}
