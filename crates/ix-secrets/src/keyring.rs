// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native keyring selection and the legacy service/account projection (FR-079).

#[cfg(not(target_os = "macos"))]
use ix_cli_kit::secrets::OsCredentialBackend;
use ix_cli_kit::secrets::{AppScope, CredentialBackend, SecretError, SecretKey};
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

#[cfg(target_os = "macos")]
fn adapter(_: &CredentialAddress) -> &'static dyn CredentialBackend {
    &native::Native
}

#[cfg(target_os = "windows")]
fn adapter(address: &CredentialAddress) -> &'static dyn CredentialBackend {
    match address {
        CredentialAddress::Legacy(_) => &native::Native,
        _ => &OsCredentialBackend,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn adapter(_: &CredentialAddress) -> &'static dyn CredentialBackend {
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

#[derive(Clone, Copy)]
enum ProbeTarget {
    #[cfg(target_os = "linux")]
    Linux,
    #[cfg(target_os = "macos")]
    Macos,
    #[cfg(target_os = "windows")]
    Windows,
    #[cfg(any(
        test,
        not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
    ))]
    Unsupported,
}

fn platform_probe() -> Result<(), SecretsError> {
    platform_probe_for(system_target())
}

fn system_target() -> ProbeTarget {
    #[cfg(target_os = "linux")]
    {
        ProbeTarget::Linux
    }
    #[cfg(target_os = "macos")]
    {
        ProbeTarget::Macos
    }
    #[cfg(target_os = "windows")]
    {
        ProbeTarget::Windows
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        ProbeTarget::Unsupported
    }
}

fn platform_probe_for(target: ProbeTarget) -> Result<(), SecretsError> {
    #[cfg(target_os = "linux")]
    if matches!(target, ProbeTarget::Linux) {
        return probe_linux();
    }
    #[cfg(target_os = "macos")]
    if matches!(target, ProbeTarget::Macos) {
        return probe_macos();
    }
    #[cfg(target_os = "windows")]
    if matches!(target, ProbeTarget::Windows) {
        return probe_windows();
    }
    #[cfg(any(
        test,
        not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
    ))]
    if matches!(target, ProbeTarget::Unsupported) {
        return probe_unsupported();
    }
    Err(SecretsErrorCode::KeyringUnavailable.into())
}

/// A target without a native store. Tests build it on every host.
#[cfg(any(
    test,
    not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
))]
#[implements("FR-079-AC-3")]
fn probe_unsupported() -> Result<(), SecretsError> {
    Err(SecretsErrorCode::KeyringUnavailable.into())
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
    native::Native.status(&scope, &key).map_err(map_error)?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn probe_windows() -> Result<(), SecretsError> {
    let scope = AppScope::try_from("ix-cli.probe").map_err(map_error)?;
    let key = SecretKey::try_from("capability").map_err(map_error)?;
    native::Native.status(&scope, &key).map_err(map_error)?;
    Ok(())
}

/// The npm binding's own service and account names, without the kit's Windows target.
///
/// On macOS the item is the kit's. The adapter exists there because the kit reports a
/// refused Keychain item as an unavailable store.
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native {
    use super::{
        AppScope, CredentialBackend, DeleteStatus, Presence, SecretError, SecretKey, SecretValue,
    };

    #[cfg(target_os = "macos")]
    use ix_trace_rs::implements;
    #[cfg(target_os = "macos")]
    use security_framework::item::{ItemClass, ItemSearchOptions};
    #[cfg(target_os = "macos")]
    use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};

    /// `errSecItemNotFound` of `SecBase.h`.
    #[cfg(target_os = "macos")]
    const ITEM_NOT_FOUND: i32 = -25300;

    pub(super) struct Native;

    impl CredentialBackend for Native {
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
            #[cfg(target_os = "macos")]
            let written = write(scope, key, value).map_err(keyring::macos::decode_error);
            #[cfg(target_os = "windows")]
            let written = entry(scope, key)?.set_password(value.expose_secret());
            written.map_err(|error| map(&error))
        }

        fn delete(&self, scope: &AppScope, key: &SecretKey) -> Result<DeleteStatus, SecretError> {
            match entry(scope, key)?.delete_credential() {
                Ok(()) => {
                    #[cfg(target_os = "macos")]
                    confirm_deleted(scope, key)?;
                    Ok(DeleteStatus::Deleted)
                }
                Err(keyring::Error::NoEntry) => Ok(DeleteStatus::AlreadyAbsent),
                Err(error) => Err(map(&error)),
            }
        }
    }

    fn entry(scope: &AppScope, key: &SecretKey) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(scope.as_str(), key.as_str()).map_err(|error| map(&error))
    }

    /// Updates the item, or adds it when it is absent.
    ///
    /// The crate's own write also adds after a refused read. macOS then reports a duplicate
    /// item, which hides the refusal.
    #[cfg(target_os = "macos")]
    #[implements("FR-079-AC-4")]
    fn write(
        scope: &AppScope,
        key: &SecretKey,
        value: &SecretValue,
    ) -> security_framework::base::Result<()> {
        let (service, account) = (scope.as_str(), key.as_str());
        let value = value.expose_secret().as_bytes();
        let keychain = SecKeychain::default_for_domain(SecPreferencesDomain::User)?;
        match keychain.find_generic_password(service, account) {
            Ok((_, mut item)) => item.set_password(value),
            Err(error) if error.code() == ITEM_NOT_FOUND => {
                keychain.add_generic_password(service, account, value)
            }
            Err(error) => Err(error),
        }
    }

    /// Fails if the item is still there after a deletion.
    ///
    /// The crate discards the status of the deletion itself, which a read-only Keychain
    /// rejects. This looks the item up without its value, so macOS does not ask the user.
    #[cfg(target_os = "macos")]
    #[implements("FR-079-AC-4")]
    fn confirm_deleted(scope: &AppScope, key: &SecretKey) -> Result<(), SecretError> {
        let found =
            SecKeychain::default_for_domain(SecPreferencesDomain::User).and_then(|keychain| {
                ItemSearchOptions::new()
                    .keychains(&[keychain])
                    .class(ItemClass::generic_password())
                    .service(scope.as_str())
                    .account(key.as_str())
                    .load_refs(true)
                    .search()
            });
        match found {
            Ok(_) => Err(SecretError::Unavailable),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
            Err(error) => Err(map(&keyring::macos::decode_error(error))),
        }
    }

    pub(super) fn map(error: &keyring::Error) -> SecretError {
        match error {
            #[cfg(target_os = "macos")]
            keyring::Error::PlatformFailure(cause) if is_refusal(&**cause) => SecretError::Locked,
            // Here the crate means a missing, invalid, read-only or unavailable keychain.
            #[cfg(target_os = "macos")]
            keyring::Error::NoStorageAccess(_) => SecretError::Unavailable,
            #[cfg(not(target_os = "macos"))]
            keyring::Error::NoStorageAccess(_) => SecretError::Locked,
            keyring::Error::PlatformFailure(_) => SecretError::Unavailable,
            _ => SecretError::BackendFailure,
        }
    }

    /// Whether macOS found the item and refused this program or session.
    #[cfg(target_os = "macos")]
    #[implements("FR-079-AC-4")]
    fn is_refusal(cause: &(dyn std::error::Error + 'static)) -> bool {
        // `errSecUserCanceled`, `errSecAuthFailed`, `errSecInteractionNotAllowed` and
        // `errSecInteractionRequired` of `SecBase.h`.
        const REFUSALS: [i32; 4] = [-128, -25293, -25308, -25315];
        cause
            .downcast_ref::<security_framework::base::Error>()
            .is_some_and(|error| REFUSALS.contains(&error.code()))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use ix_trace_rs::trace;
    use security_framework::base::Error;

    use super::native::map;
    use super::{SecretsErrorCode as Code, map_error};

    #[test]
    #[trace("FR-079-AC-4")]
    fn a_refused_item_is_distinct_from_an_unavailable_store() {
        for (status, expected) in [
            (-128, Code::KeyringLocked),
            (-25293, Code::KeyringLocked),
            (-25308, Code::KeyringLocked),
            (-25315, Code::KeyringLocked),
            (-25291, Code::KeyringUnavailable),
            (-25292, Code::KeyringUnavailable),
            (-25294, Code::KeyringUnavailable),
            (-25295, Code::KeyringUnavailable),
            (-25307, Code::KeyringUnavailable),
        ] {
            let error = keyring::macos::decode_error(Error::from_code(status));
            assert_eq!(map_error(map(&error)).code(), expected, "{status}");
        }
    }
}

#[cfg(test)]
mod unsupported_target {
    use ix_trace_rs::trace;

    use super::{ProbeTarget, SecretsErrorCode, platform_probe_for};

    #[test]
    #[trace("FR-079-AC-3")]
    fn the_platform_dispatch_refuses_a_target_without_a_store() {
        assert_eq!(
            platform_probe_for(ProbeTarget::Unsupported).map_err(|error| error.code()),
            Err(SecretsErrorCode::KeyringUnavailable)
        );
    }
}
