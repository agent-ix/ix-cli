// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The base distribution's secret stores for installed modules (FR-182).

use std::ffi::OsString;
use std::path::PathBuf;

use clap::ArgMatches;
use ix_config::ConfigRoots;
use ix_marketplace::InstallScope;
use ix_marketplace::lifecycle::{InstalledModules, ModuleSecrets};
use ix_module::protocol::BrokerFailure;
use ix_secrets::{
    AgeStores, CredentialSource, Declaration, Keyring, LegacyId, ModuleAddress, SecretsError,
    SecretsErrorCode, admitted_root,
};
use ix_trace_rs::implements;

use super::session_with_age;
use crate::diagnostics::HostError;

/// Answers a route's secret requirements from the store of the receipt's scope.
pub(crate) struct ScopedModuleSecrets<K> {
    roots: ConfigRoots,
    keyring: K,
    age_selector: Option<OsString>,
}

impl<K> ScopedModuleSecrets<K> {
    /// Records the invocation's inputs without reading storage.
    pub(crate) const fn new(
        roots: ConfigRoots,
        keyring: K,
        age_selector: Option<OsString>,
    ) -> Self {
        Self {
            roots,
            keyring,
            age_selector,
        }
    }
}

impl<K: Keyring + Clone> ModuleSecrets for ScopedModuleSecrets<K> {
    #[implements("FR-132-AC-2", "FR-182-AC-3")]
    fn contains(&self, scope: &InstallScope, id: &str) -> Result<bool, BrokerFailure> {
        // Admission limits manifest names, so a malformed ID is damaged state.
        let id = LegacyId::try_new(id).map_err(|_| BrokerFailure::StateInvalid)?;
        let (declaration, root) =
            declaration(scope, &id).map_err(|_| BrokerFailure::StateInvalid)?;
        // This session only reads, so it needs no search for a TypeScript `ix`.
        let age = AgeStores::new(root, self.age_selector.clone(), None);
        let session = session_with_age(&self.roots, self.keyring.clone(), age)
            .map_err(|_| BrokerFailure::StateInvalid)?;
        let source = session
            .which(&declaration)
            .map_err(|_| BrokerFailure::StorageUnavailable)?;
        Ok(source != CredentialSource::Unset)
    }
}

/// The declaration and user root of one module secret in `scope`.
fn declaration(
    scope: &InstallScope,
    id: &LegacyId,
) -> Result<(Declaration, PathBuf), SecretsError> {
    let root = admitted_root(scope.state_root());
    let address = ModuleAddress::for_scope(&root, scope.project_root(), id)?;
    Ok((Declaration::module(address), root))
}

/// Binds a management command to the selected scope's module store.
#[implements("FR-182-AC-4")]
pub(super) fn management_declaration(
    roots: &ConfigRoots,
    args: &ArgMatches,
    id: &LegacyId,
    removing: bool,
) -> Result<(Declaration, PathBuf), HostError> {
    let scope = crate::lifecycle::installed_scope(args, roots)?;
    if !removing {
        require_declared(&crate::installed::compose_roots(roots), &scope, id)?;
    }
    Ok(declaration(&scope, id)?)
}

/// Refuses an ID that no active module of the scope declares.
pub(crate) fn require_declared(
    modules: &InstalledModules,
    scope: &InstallScope,
    id: &LegacyId,
) -> Result<(), SecretsError> {
    let declared = id
        .as_str()
        .split_once('.')
        .is_some_and(|(namespace, name)| modules.declares_secret(scope, namespace, name));
    if declared {
        Ok(())
    } else {
        Err(SecretsErrorCode::Undeclared.into())
    }
}
