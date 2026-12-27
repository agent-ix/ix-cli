// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared and isolated age storage authority (FR-080, FR-081).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;

use crate::events::{AgeStore as Store, Observation};
use crate::policy::{AgeMutation, AgeWriteRefusal, SharedWriter, authorize_age_write};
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
#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "macos-age")))]
mod typescript;
#[cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "macos-age"))))]
mod unsupported;
#[cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "macos-age"))))]
use unsupported as platform;

use platform::shared;

/// The user-root-based age stores and the operator's invocation selector.
pub struct AgeStores {
    user_root: PathBuf,
    selector: Option<OsString>,
    program_path: Option<OsString>,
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
            program_path: None,
        }
    }

    /// Sets the operator's `PATH`, used to locate a TypeScript `ix` for shared-store writes.
    #[must_use]
    pub fn with_program_path(mut self, program_path: Option<OsString>) -> Self {
        self.program_path = program_path;
        self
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

    #[implements("FR-080-AC-3", "FR-081-AC-1", "FR-204-AC-5")]
    pub(crate) fn preflight(&self, address: &CredentialAddress) -> Result<(), SecretsError> {
        let file = self.write_target(address)?;
        match file.store {
            Store::Shared => shared::preflight(&self.user_root, self.programs()),
            store => platform::preflight(&self.user_root, store),
        }
    }

    pub(crate) fn set(
        &self,
        address: &CredentialAddress,
        value: &SecretValue,
        cancelled: &dyn Fn() -> bool,
        observation: &mut Observation<'_>,
    ) -> Result<(), SecretsError> {
        let file = self.write_target(address)?;
        let root = &self.user_root;
        match file.store {
            Store::Shared => {
                shared::set(root, self.programs(), &file, value, cancelled, observation)
            }
            _ => platform::set(root, &file, value, cancelled, observation),
        }
    }

    pub(crate) fn delete(
        &self,
        address: &CredentialAddress,
        cancelled: &dyn Fn() -> bool,
        observation: &mut Observation<'_>,
    ) -> Result<DeleteStatus, SecretsError> {
        let file = self.write_target(address)?;
        let root = &self.user_root;
        match file.store {
            Store::Shared => shared::delete(root, self.programs(), &file, cancelled, observation),
            _ => platform::delete(root, &file, cancelled, observation),
        }
    }

    #[implements("FR-080-AC-5")]
    pub(crate) fn import(
        &self,
        cancelled: &dyn Fn() -> bool,
        observation: &mut Observation<'_>,
    ) -> Result<(), SecretsError> {
        self.authorize(AgeMutation::Import)?;
        platform::import(&self.user_root, cancelled, observation)
    }

    /// Checks that a takeover of the shared store is possible, without changing anything.
    ///
    /// # Errors
    /// Returns [`SecretsErrorCode::TypeScriptIxPresent`] with its path, or the reason that
    /// the store cannot be read completely on this filesystem or platform.
    pub fn check_takeover(&self, cancelled: &dyn Fn() -> bool) -> Result<(), SecretsError> {
        shared::check_takeover(&self.user_root, self.programs(), cancelled)
    }

    /// Records the operator's takeover of the shared store for this user root.
    ///
    /// The caller has the operator's confirmation that no npm `ix` is in use. Returns
    /// whether the root had no takeover before.
    ///
    /// # Errors
    /// Returns a [`Self::check_takeover`] refusal, an interruption or a write failure.
    pub fn take_over(&self, cancelled: &dyn Fn() -> bool) -> Result<bool, SecretsError> {
        shared::take_over(&self.user_root, self.programs(), cancelled)
    }

    /// Returns the shared store to the npm `ix`. Returns whether a takeover existed.
    ///
    /// # Errors
    /// Returns an interruption, or a read or write failure of the record.
    pub fn undo_takeover(&self, cancelled: &dyn Fn() -> bool) -> Result<bool, SecretsError> {
        shared::undo_takeover(&self.user_root, cancelled)
    }

    fn programs(&self) -> Option<&OsStr> {
        self.program_path.as_deref()
    }

    /// Applies the mutation policy to the selection and the shared store's writer.
    #[implements("FR-080-AC-3", "FR-080-AC-5", "FR-204-AC-5", "FR-204-AC-6")]
    fn authorize(&self, mutation: AgeMutation) -> Result<AgeSelection, SecretsError> {
        let selection = self.selection()?;
        let writer = match (selection, mutation) {
            // A record that cannot be read gives Rust no authority.
            (AgeSelection::Shared, AgeMutation::Entry) => {
                shared::writer(&self.user_root).unwrap_or(SharedWriter::Npm)
            }
            (AgeSelection::Isolated, _) | (_, AgeMutation::Import) => SharedWriter::Npm,
        };
        authorize_age_write(selection, writer, mutation).map_err(write_refusal)?;
        Ok(selection)
    }

    fn write_target<'a>(
        &self,
        address: &'a CredentialAddress,
    ) -> Result<SecretFile<'a>, SecretsError> {
        match (self.authorize(AgeMutation::Entry)?, address) {
            (AgeSelection::Shared, CredentialAddress::Legacy(id)) => {
                Ok(file(Store::Shared, id.parts()))
            }
            // The npm `ix` has no such credentials, so the shared store holds none.
            (
                AgeSelection::Shared,
                CredentialAddress::Catalog(_) | CredentialAddress::Module(_),
            ) => Err(SecretsErrorCode::AgeSelectionInvalid.into()),
            (AgeSelection::Isolated, address) => Ok(isolated(address)),
        }
    }
}

fn write_refusal(refusal: AgeWriteRefusal) -> SecretsError {
    match refusal {
        AgeWriteRefusal::SharedReadOnly => SecretsErrorCode::SharedAgeReadOnly,
        AgeWriteRefusal::IsolatedSelectionRequired => SecretsErrorCode::AgeSelectionInvalid,
    }
    .into()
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
