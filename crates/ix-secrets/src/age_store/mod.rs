// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared and isolated age storage authority (FR-080, FR-081).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;

use crate::{
    CredentialAddress, DeleteStatus, Presence, SecretValue, SecretsError, SecretsErrorCode,
};

#[cfg(target_os = "linux")]
mod format;
#[cfg(target_os = "linux")]
mod fs;
#[cfg(target_os = "linux")]
mod platform;
#[cfg(not(target_os = "linux"))]
mod unsupported;
#[cfg(not(target_os = "linux"))]
use unsupported as platform;

/// The authority selected for age operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgeSelection {
    /// The shared npm store, with read-only access.
    Shared,
    /// The operator-selected Rust store, with write access.
    Isolated,
}

/// The user-root-based age stores and the operator's invocation selector.
pub struct AgeStores {
    user_root: PathBuf,
    selector: Option<OsString>,
}

impl AgeStores {
    /// Records the admitted absolute user root and operator-only `IX_AGE_STORE` value.
    ///
    /// Construction has no I/O and does not apply the selector to other backends.
    #[must_use]
    pub const fn new(user_root: PathBuf, selector: Option<OsString>) -> Self {
        Self {
            user_root,
            selector,
        }
    }

    /// Returns the user root so the host can identify the relevant store in a report.
    #[must_use]
    pub fn user_root(&self) -> &Path {
        &self.user_root
    }

    /// Resolves the operator's selector for age storage.
    ///
    /// # Errors
    /// Returns [`SecretsErrorCode::AgeSelectionInvalid`] for an unsupported selector.
    #[implements("FR-081-AC-1")]
    pub fn selection(&self) -> Result<AgeSelection, SecretsError> {
        match self.selector.as_deref() {
            None => Ok(AgeSelection::Shared),
            Some(value) if value.is_empty() => Ok(AgeSelection::Shared),
            Some(value) if value == "isolated" => Ok(AgeSelection::Isolated),
            Some(_) => Err(SecretsErrorCode::AgeSelectionInvalid.into()),
        }
    }

    pub(crate) fn get(
        &self,
        address: &CredentialAddress,
    ) -> Result<Option<SecretValue>, SecretsError> {
        let Some(file) = self.read_target(address)? else {
            return Ok(None);
        };
        platform::get(&self.user_root, &file)
    }

    pub(crate) fn status(&self, address: &CredentialAddress) -> Result<Presence, SecretsError> {
        let Some(file) = self.read_target(address)? else {
            return Ok(Presence::Absent);
        };
        platform::status(&self.user_root, &file)
    }

    fn read_target<'a>(
        &self,
        address: &'a CredentialAddress,
    ) -> Result<Option<SecretFile<'a>>, SecretsError> {
        Ok(Some(match self.selection()? {
            AgeSelection::Shared => match address {
                CredentialAddress::Legacy(id) => file(Store::Shared, id.parts()),
                CredentialAddress::Catalog(_) => return Ok(None),
            },
            AgeSelection::Isolated => isolated(address),
        }))
    }

    #[implements("FR-080-AC-3", "FR-081-AC-1")]
    pub(crate) fn preflight(&self, address: &CredentialAddress) -> Result<(), SecretsError> {
        let file = self.write_target(address)?;
        platform::preflight(&self.user_root, file.store)
    }

    pub(crate) fn set(
        &self,
        address: &CredentialAddress,
        value: &SecretValue,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), SecretsError> {
        let file = self.write_target(address)?;
        platform::set(&self.user_root, &file, value, cancelled)
    }

    pub(crate) fn delete(
        &self,
        address: &CredentialAddress,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DeleteStatus, SecretsError> {
        let file = self.write_target(address)?;
        platform::delete(&self.user_root, &file, cancelled)
    }

    pub(crate) fn import(&self, cancelled: &dyn Fn() -> bool) -> Result<(), SecretsError> {
        if self.selection()? == AgeSelection::Shared {
            return Err(SecretsErrorCode::AgeSelectionInvalid.into());
        }
        platform::import(&self.user_root, cancelled)
    }

    #[implements("FR-080-AC-3")]
    fn write_target<'a>(
        &self,
        address: &'a CredentialAddress,
    ) -> Result<SecretFile<'a>, SecretsError> {
        if self.selection()? == AgeSelection::Shared {
            return Err(SecretsErrorCode::SharedAgeReadOnly.into());
        }
        Ok(isolated(address))
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Store {
    Shared,
    Legacy,
    Catalog,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct SecretFile<'a> {
    store: Store,
    namespace: &'a str,
    name: &'a str,
}

fn file<'a>(store: Store, (namespace, name): (&'a str, &'a str)) -> SecretFile<'a> {
    SecretFile {
        store,
        namespace,
        name,
    }
}

fn isolated(address: &CredentialAddress) -> SecretFile<'_> {
    match address {
        CredentialAddress::Legacy(id) => file(Store::Legacy, id.parts()),
        CredentialAddress::Catalog(catalog) => file(Store::Catalog, ("catalog", catalog.key())),
    }
}
