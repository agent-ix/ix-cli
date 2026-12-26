// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable, sanitized credential failures.

use std::fmt;
use std::path::{Path, PathBuf};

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
    /// The npm entrypoint writes the shared age store, so Rust only reads it.
    SharedAgeReadOnly => ("secret_shared_age_read_only", "Edit shared age with the npm entrypoint, take it over with ix config takeover, or select isolated age with IX_AGE_STORE=isolated"),
    /// An `ix` on `PATH` is the TypeScript version, which writes shared age without a lock.
    TypeScriptIxPresent => ("secret_typescript_ix_present", "The TypeScript ix on PATH also writes the shared age store. Remove or upgrade it and retry, or edit shared age with it"),
    /// Credential Manager, Keychain or Secret Service denied access.
    KeyringLocked => ("secret_keyring_locked", "Unlock the operating-system keyring, allow access if it asks, and retry. Over SSH, macOS cannot ask"),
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
    PermissionsDenied => ("secret_permissions_denied", "Access to the reported path is unsafe or cannot be verified. The config root and credential directories need mode 0700, and credential files need 0600. If the path is above the config root, select another root"),
    /// A blob failed age authentication or plaintext decoding.
    CiphertextInvalid => ("secret_ciphertext_invalid", "Restore the encrypted credentials from backup"),
    /// An age path is outside the admitted layout or contains an alias.
    AgeAlias => ("secret_age_alias", "Select a user root with separate, regular age storage paths"),
    /// A persisted or supplied value exceeded the age size or count limit.
    AgeLimit => ("secret_age_limit", "The age data exceeds the supported storage limit"),
    /// This target cannot establish age filesystem protections.
    AgeUnavailable => ("secret_age_unavailable", "Protected age storage is unavailable on this filesystem or platform. Use the operating-system keyring, the declared environment override, or a config root on Linux ext4, Btrfs or tmpfs or on a local macOS APFS volume"),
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

/// A credential operation failure carrying an allowlisted message and code.
///
/// A refused age path is storage metadata and can accompany the code. File contents
/// and backend error text cannot.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[error("{code}: {}{}", .code.message(), Place(.refused.as_deref()))]
pub struct SecretsError {
    code: SecretsErrorCode,
    refused: Option<Box<Refused>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Refused {
    path: PathBuf,
    filesystem: Option<&'static str>,
}

struct Place<'a>(Option<&'a Refused>);

impl fmt::Display for Place<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(refused) = self.0 else {
            return Ok(());
        };
        // Debug formatting escapes control characters in an operator-selected path.
        write!(f, " ({:?}", refused.path.to_string_lossy())?;
        if let Some(name) = refused.filesystem {
            write!(f, " is on {name}")?;
        }
        f.write_str(")")
    }
}

impl SecretsError {
    /// Returns the machine-readable failure classification.
    #[must_use]
    pub const fn code(&self) -> SecretsErrorCode {
        self.code
    }

    /// Returns the age path that the operation refused, if one was identified.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.refused.as_deref().map(|refused| &*refused.path)
    }

    /// Returns the filesystem that made the refused path ineligible.
    #[must_use]
    pub fn filesystem(&self) -> Option<&'static str> {
        self.refused
            .as_deref()
            .and_then(|refused| refused.filesystem)
    }

    /// Names the refused path.
    #[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
    pub(crate) fn at(self, path: impl Into<PathBuf>) -> Self {
        self.refuse(path.into(), None)
    }

    /// Names the refused path and the filesystem that holds it.
    #[cfg(target_os = "linux")]
    pub(crate) fn on(self, filesystem: &'static str, path: impl Into<PathBuf>) -> Self {
        self.refuse(path.into(), Some(filesystem))
    }

    #[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
    fn refuse(self, path: PathBuf, filesystem: Option<&'static str>) -> Self {
        Self {
            refused: Some(Box::new(Refused { path, filesystem })),
            ..self
        }
    }
}

impl From<SecretsErrorCode> for SecretsError {
    fn from(code: SecretsErrorCode) -> Self {
        Self {
            code,
            refused: None,
        }
    }
}
