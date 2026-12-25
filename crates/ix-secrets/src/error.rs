// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable, sanitized credential failures.

use std::fmt;

use thiserror::Error;

macro_rules! error_codes {
    ($($(#[$meta:meta])* $name:ident => ($code:literal, $message:literal)),+ $(,)?) => {
        /// A stable classification for credential policy, availability and storage failures.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #[non_exhaustive]
        pub enum SecretsErrorCode { $($(#[$meta])* $name),+ }

        impl SecretsErrorCode {
            /// Returns the stable identifier used by diagnostics.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$name => $code),+ }
            }

            /// Returns all currently defined identifiers.
            #[must_use]
            pub const fn all() -> &'static [Self] {
                &[$(Self::$name),+]
            }

            /// Looks up the code by its stable identifier.
            #[must_use]
            pub fn from_code(code: &str) -> Option<Self> {
                match code { $($code => Some(Self::$name)),+, _ => None }
            }

            const fn message(self) -> &'static str {
                match self { $(Self::$name => $message),+ }
            }
        }
    };
}

error_codes! {
    /// An identifier cannot be represented in its storage namespace.
    IdInvalid => ("secret_id_invalid", "Invalid credential identifier"),
    /// An interactive request did not identify an admitted declaration.
    Undeclared => ("secret_undeclared", "Credential is not declared"),
    /// An environment name, encoding or backend mode is invalid.
    EnvironmentInvalid => ("secret_environment_invalid", "Invalid credential environment setting"),
    /// A declared environment override prevents a stored set.
    EnvironmentOverride => ("secret_environment_override", "Clear the declared environment override before storing a value"),
    /// Stored deletion left an effective environment override.
    EnvironmentRetained => ("secret_environment_retained", "The declared environment still supplies this credential (which=env)"),
    /// A set supplies an empty value.
    EmptyValue => ("secret_empty_value", "Enter a nonempty credential value"),
    /// The terminal could not complete protected input.
    PromptFailed => ("secret_prompt_failed", "Could not read protected terminal input"),
    /// A catalog reference has no unique authorized binding in the selected registry.
    CatalogBindingDenied => ("secret_catalog_binding_denied", "Select a credential reference bound to exactly one registered private catalog"),
    /// A credential operation was cancelled before accessing storage.
    Interrupted => ("secret_interrupted", "Credential input was cancelled or unavailable. Use terminal stdin and stderr for protected input"),
    /// The isolated age selector is invalid or absent where required.
    AgeSelectionInvalid => ("secret_age_selection_invalid", "Select isolated age with IX_AGE_STORE=isolated"),
    /// A shared age store can be read during coexistence.
    SharedAgeReadOnly => ("secret_shared_age_read_only", "Edit shared age with the npm entrypoint or select isolated age"),
    /// Credential Manager, Keychain or Secret Service denied access.
    KeyringLocked => ("secret_keyring_locked", "Unlock the operating-system keyring and retry"),
    /// No compatible OS credential store is reachable.
    KeyringUnavailable => ("secret_keyring_unavailable", "The operating-system keyring is unavailable"),
    /// An OS store operation failed for another reason.
    KeyringFailed => ("secret_keyring_failed", "The operating-system keyring operation failed"),
    /// Existing ciphertext has no identity.
    IdentityMissing => ("secret_identity_missing", "Restore the age identity from backup"),
    /// The identity could not be read.
    IdentityUnreadable => ("secret_identity_unreadable", "The age identity could not be read"),
    /// The identity is malformed or unsupported.
    IdentityInvalid => ("secret_identity_invalid", "Restore a valid age identity from backup"),
    /// The store contains a file or directory with unsafe ownership or access.
    PermissionsDenied => ("secret_permissions_denied", "Restore owner-only access to the age store"),
    /// A blob failed age authentication or plaintext decoding.
    CiphertextInvalid => ("secret_ciphertext_invalid", "Restore the encrypted credentials from backup"),
    /// An age path is outside the admitted layout or contains an alias.
    AgeAlias => ("secret_age_alias", "Select a user root with separate, regular age storage paths"),
    /// A persisted or supplied value exceeded the age size or count limit.
    AgeLimit => ("secret_age_limit", "The age data exceeds the supported storage limit"),
    /// This target cannot establish age filesystem protections.
    AgeUnavailable => ("secret_age_unavailable", "Protected age storage is unavailable on this target"),
    /// The backend could not acquire its bounded writer lock.
    AgeBusy => ("secret_age_busy", "Wait for the current age writer and retry"),
    /// An age import had no initialized source.
    AgeSourceMissing => ("secret_age_source_missing", "Select a user root with a legacy age store to import"),
    /// Legacy store contents changed during import.
    AgeSourceChanged => ("secret_age_source_changed", "Stop legacy age writers before importing again"),
    /// Import or initial publication found an existing destination.
    AgeDestinationOccupied => ("secret_age_destination_occupied", "The isolated age store is already initialized"),
    /// An age storage read failed.
    AgeReadFailed => ("secret_age_read_failed", "The age store could not be read"),
    /// An age storage write failed before publication.
    AgeWriteFailed => ("secret_age_write_failed", "The age write could not be prepared or published"),
    /// An age mutation was cancelled before publication.
    AgeInterrupted => ("secret_age_interrupted", "The age write was interrupted before publication"),
    /// The age commit is visible but its durability is uncertain.
    AgeCommitUnconfirmed => ("secret_age_commit_unconfirmed", "Check the current age state before retrying the write"),
}

impl fmt::Display for SecretsErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A credential operation failure carrying only an allowlisted message and code.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[error("{code}: {}", .code.message())]
pub struct SecretsError {
    code: SecretsErrorCode,
}

impl SecretsError {
    /// Returns the machine-readable failure classification.
    #[must_use]
    pub const fn code(self) -> SecretsErrorCode {
        self.code
    }
}

impl From<SecretsErrorCode> for SecretsError {
    fn from(code: SecretsErrorCode) -> Self {
        Self { code }
    }
}
