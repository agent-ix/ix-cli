// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared and isolated age storage authority (FR-080, FR-081).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;

use crate::policy::{AgeMutation, AgeWriteRefusal, authorize_age_write};
use crate::{
    AgeSelection, CredentialAddress, DeleteStatus, Presence, SecretValue, SecretsError,
    SecretsErrorCode,
};

#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
mod format;
#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
mod fs;
#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
mod platform;
#[cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "macos-age"))))]
mod unsupported;
#[cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "macos-age"))))]
use unsupported as platform;

/// The user-root-based age stores and the operator's invocation selector.
pub struct AgeStores {
    user_root: PathBuf,
    selector: Option<OsString>,
}

/// Resolves links in the operator's selected user root before it reaches [`AgeStores`].
///
/// Components without a resolvable target keep their spelling. The age store follows no
/// links, so it refuses a dangling link and creates only plain directories.
#[must_use]
#[implements("FR-080-AC-12")]
pub fn admitted_root(user: &Path) -> PathBuf {
    for ancestor in user.ancestors() {
        if let (Ok(mut root), Ok(missing)) = (ancestor.canonicalize(), user.strip_prefix(ancestor))
        {
            root.extend(missing);
            return root;
        }
    }
    user.to_owned()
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
                CredentialAddress::Catalog(_) | CredentialAddress::Module(_) => return Ok(None),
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

    #[implements("FR-080-AC-5")]
    pub(crate) fn import(&self, cancelled: &dyn Fn() -> bool) -> Result<(), SecretsError> {
        authorize_age_write(self.selection()?, AgeMutation::Import).map_err(write_refusal)?;
        platform::import(&self.user_root, cancelled)
    }

    #[implements("FR-080-AC-3", "FR-080-AC-5")]
    fn write_target<'a>(
        &self,
        address: &'a CredentialAddress,
    ) -> Result<SecretFile<'a>, SecretsError> {
        authorize_age_write(self.selection()?, AgeMutation::Entry).map_err(write_refusal)?;
        Ok(isolated(address))
    }
}

fn write_refusal(refusal: AgeWriteRefusal) -> SecretsError {
    match refusal {
        AgeWriteRefusal::SharedReadOnly => SecretsErrorCode::SharedAgeReadOnly,
        AgeWriteRefusal::IsolatedSelectionRequired => SecretsErrorCode::AgeSelectionInvalid,
    }
    .into()
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Store {
    Shared,
    Legacy,
    Catalog,
    Module,
}

#[cfg_attr(
    not(any(target_os = "linux", all(target_os = "macos", feature = "macos-age"))),
    allow(dead_code)
)]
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
        CredentialAddress::Module(module) => {
            file(Store::Module, (module.namespace(), module.key()))
        }
    }
}
