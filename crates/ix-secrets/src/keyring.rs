// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native keyring selection and the legacy service/account projection (FR-079).

use ix_cli_kit::secrets::{
    AppScope, CredentialBackend, OsCredentialBackend, SecretError, SecretKey,
};
use ix_trace_rs::implements;

use crate::{
    CredentialAddress, DeleteStatus, Presence, SecretValue, SecretsError, SecretsErrorCode,
};

/// A credential store whose readiness can be checked without writing an entry.
pub trait Keyring {
    /// Checks the OS store independently of a requested credential's presence.
    ///
    /// # Errors
    /// Returns a typed access or capability failure.
    fn probe(&self) -> Result<(), SecretsError>;

    /// Reads an optional credential from the chosen store.
    ///
    /// # Errors
    /// Returns a typed keyring failure.
    fn get(&self, address: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError>;

    /// Checks an entry's presence without returning its value.
    ///
    /// # Errors
    /// Returns a typed keyring failure.
    fn status(&self, address: &CredentialAddress) -> Result<Presence, SecretsError>;

    /// Creates or replaces one credential.
    ///
    /// # Errors
    /// Returns a typed keyring failure.
    fn set(&self, address: &CredentialAddress, value: &SecretValue) -> Result<(), SecretsError>;

    /// Removes a credential if present.
    ///
    /// # Errors
    /// Returns a typed keyring failure.
    fn delete(&self, address: &CredentialAddress) -> Result<DeleteStatus, SecretsError>;
}

/// The native operating-system keyring.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemKeyring;

impl Keyring for SystemKeyring {
    #[implements("FR-079-AC-2", "FR-079-AC-3")]
    fn probe(&self) -> Result<(), SecretsError> {
        platform_probe()
    }

    #[implements("FR-079-AC-1", "FR-079-AC-3")]
    fn get(&self, address: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        let (scope, key) = kit_address(address)?;
        adapter(address).get(&scope, &key).map_err(map_error)
    }

    #[implements("FR-079-AC-3")]
    fn status(&self, address: &CredentialAddress) -> Result<Presence, SecretsError> {
        let (scope, key) = kit_address(address)?;
        adapter(address).status(&scope, &key).map_err(map_error)
    }

    #[implements("FR-079-AC-1")]
    fn set(&self, address: &CredentialAddress, value: &SecretValue) -> Result<(), SecretsError> {
        let (scope, key) = kit_address(address)?;
        adapter(address).set(&scope, &key, value).map_err(map_error)
    }

    #[implements("FR-079-AC-1", "FR-079-AC-3")]
    fn delete(&self, address: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        let (scope, key) = kit_address(address)?;
        adapter(address).delete(&scope, &key).map_err(map_error)
    }
}

fn kit_address(address: &CredentialAddress) -> Result<(AppScope, SecretKey), SecretsError> {
    let (service, account) = address.keyring_parts();
    Ok((
        AppScope::try_from(service).map_err(map_error)?,
        SecretKey::try_from(account).map_err(map_error)?,
    ))
}

fn adapter(_address: &CredentialAddress) -> &'static dyn CredentialBackend {
    #[cfg(target_os = "windows")]
    if matches!(_address, CredentialAddress::Legacy(_)) {
        return &windows::Legacy;
    }
    &OsCredentialBackend
}

fn map_error(error: SecretError) -> SecretsError {
    match error {
        SecretError::InvalidScope | SecretError::InvalidKey => SecretsErrorCode::IdInvalid,
        SecretError::InvalidEnvironment => SecretsErrorCode::EnvironmentInvalid,
        SecretError::Locked => SecretsErrorCode::KeyringLocked,
        SecretError::Unavailable => SecretsErrorCode::KeyringUnavailable,
        SecretError::BackendFailure => SecretsErrorCode::KeyringFailed,
    }
    .into()
}

fn platform_probe() -> Result<(), SecretsError> {
    #[cfg(target_os = "linux")]
    {
        probe_linux()
    }
    #[cfg(target_os = "macos")]
    {
        probe_macos()
    }
    #[cfg(target_os = "windows")]
    {
        probe_windows()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err(SecretsErrorCode::KeyringUnavailable.into())
    }
}

#[cfg(target_os = "linux")]
fn probe_linux() -> Result<(), SecretsError> {
    use dbus_secret_service::{EncryptionType, Error, SecretService};

    let map_probe_error = |error| match error {
        Error::Locked | Error::Prompt => SecretsErrorCode::KeyringLocked,
        _ => SecretsErrorCode::KeyringUnavailable,
    };
    let session = SecretService::connect_with_max_prompt_timeout(EncryptionType::Dh, 0)
        .map_err(map_probe_error)?;
    let collection = session.get_default_collection().map_err(map_probe_error)?;
    if collection.is_locked().map_err(map_probe_error)? {
        return Err(SecretsErrorCode::KeyringLocked.into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn probe_macos() -> Result<(), SecretsError> {
    security_framework::os::macos::keychain::SecKeychain::default()
        .map_err(|_| SecretsErrorCode::KeyringUnavailable)?;
    let scope = AppScope::try_from("ix-cli.probe").map_err(map_error)?;
    let key = SecretKey::try_from("capability").map_err(map_error)?;
    OsCredentialBackend
        .status(&scope, &key)
        .map_err(map_error)?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn probe_windows() -> Result<(), SecretsError> {
    let scope = AppScope::try_from("ix-cli.probe").map_err(map_error)?;
    let key = SecretKey::try_from("capability").map_err(map_error)?;
    windows::Legacy.status(&scope, &key).map_err(map_error)?;
    Ok(())
}

#[cfg(target_os = "windows")]
mod windows {
    use super::{
        AppScope, CredentialBackend, DeleteStatus, Presence, SecretError, SecretKey, SecretValue,
    };

    pub(super) struct Legacy;

    impl CredentialBackend for Legacy {
        fn get(
            &self,
            scope: &AppScope,
            key: &SecretKey,
        ) -> Result<Option<SecretValue>, SecretError> {
            match entry(scope, key)?.get_password() {
                Ok(value) => Ok(Some(SecretValue::new(value))),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(map(&error)),
            }
        }

        fn status(&self, scope: &AppScope, key: &SecretKey) -> Result<Presence, SecretError> {
            match entry(scope, key)?.get_attributes() {
                Ok(_) => Ok(Presence::Present),
                Err(keyring::Error::NoEntry) => Ok(Presence::Absent),
                Err(error) => Err(map(&error)),
            }
        }

        fn set(
            &self,
            scope: &AppScope,
            key: &SecretKey,
            value: &SecretValue,
        ) -> Result<(), SecretError> {
            entry(scope, key)?
                .set_password(value.expose_secret())
                .map_err(|error| map(&error))
        }

        fn delete(&self, scope: &AppScope, key: &SecretKey) -> Result<DeleteStatus, SecretError> {
            match entry(scope, key)?.delete_credential() {
                Ok(()) => Ok(DeleteStatus::Deleted),
                Err(keyring::Error::NoEntry) => Ok(DeleteStatus::AlreadyAbsent),
                Err(error) => Err(map(&error)),
            }
        }
    }

    fn entry(scope: &AppScope, key: &SecretKey) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(scope.as_str(), key.as_str()).map_err(|error| map(&error))
    }

    fn map(error: &keyring::Error) -> SecretError {
        match error {
            keyring::Error::NoStorageAccess(_) => SecretError::Locked,
            keyring::Error::PlatformFailure(_) => SecretError::Unavailable,
            _ => SecretError::BackendFailure,
        }
    }
}
