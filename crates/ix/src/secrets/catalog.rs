// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bind catalog authorization to a current registration in the selected user registry.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ix_config::ConfigRoots;
use ix_marketplace::{
    CatalogAuthorization, CatalogCache, CatalogCredentialLookup, CatalogCredentialRef,
    CatalogError, CatalogErrorCode, CatalogSource, CatalogSources, SourceLocation,
};
use ix_secrets::policy::authorizes_catalog;
use ix_secrets::{
    CatalogAddress, Declaration, Keyring, SecretsError, SecretsErrorCode, SystemKeyring,
    admitted_root,
};
use ix_trace_rs::implements;

use super::{InvocationSecrets, session_for};
use crate::diagnostics::HostError;

#[cfg(all(test, target_os = "linux"))]
#[path = "catalog_tests.rs"]
mod tests;

pub(crate) fn registry(root: &Path) -> CatalogSources {
    CatalogSources::new(root.join("marketplace"))
}

/// Setting that keeps or removes the official catalog for one environment.
const OFFICIAL_CATALOG: &str = "IX_OFFICIAL_CATALOG";

fn official_enabled(setting: Option<&OsStr>) -> Result<bool, CatalogError> {
    match setting.map(OsStr::to_str) {
        None | Some(Some("on")) => Ok(true),
        Some(Some("off")) => Ok(false),
        Some(_) => Err(CatalogError::new(
            CatalogErrorCode::SourceInvalid,
            "IX_OFFICIAL_CATALOG accepts `on` or `off`",
        )),
    }
}

/// The official registration followed by the operator's own, as discovery and install read them.
#[implements("FR-186-AC-1", "FR-186-AC-4")]
pub(crate) fn configured_sources(root: &Path) -> Result<Vec<CatalogSource>, CatalogError> {
    let mut sources = Vec::new();
    if official_enabled(std::env::var_os(OFFICIAL_CATALOG).as_deref())? {
        sources.push(CatalogSource::official()?);
    }
    sources.extend(registry(root).list()?);
    Ok(sources)
}

/// The snapshots of this configuration, with the catalog that this distribution carries.
///
/// A distribution carries its catalog in the directory `ix-catalog` beside the `ix` executable.
#[implements("FR-186-AC-6", "FR-187-AC-1", "FR-202-AC-6")]
pub(crate) fn catalog_cache(roots: &ConfigRoots) -> Result<CatalogCache, CatalogError> {
    let mut reserved = crate::routes::reserved_roots();
    reserved.extend(crate::optional::reserved_routes().into_keys().flatten());
    reserved.extend(["quire", "quoin", "assurance", "signet", "fsl"].map(str::to_owned));
    let cache = CatalogCache::new(roots.cache().join("marketplace"))
        .with_assignment_policy(CatalogSource::private_endpoints()?, reserved)
        .with_registry(roots.user().join("marketplace"));
    Ok(match distribution_catalog() {
        Some(directory) => cache.with_bundle(directory),
        None => cache,
    })
}

/// Where this distribution carries its catalog, whether or not the directory exists.
pub(crate) fn distribution_catalog() -> Option<PathBuf> {
    let executable = std::env::current_exe().and_then(|path| path.canonicalize());
    Some(executable.ok()?.parent()?.join("ix-catalog"))
}

/// Lazy credential port. Public and cached reads leave the session uninitialized.
pub(crate) struct CatalogCredentials<'a, K = SystemKeyring> {
    roots: &'a ConfigRoots,
    keyring: K,
    session: OnceLock<Result<(PathBuf, InvocationSecrets<K>), HostError>>,
}

impl<'a> CatalogCredentials<'a> {
    pub(crate) const fn new(roots: &'a ConfigRoots) -> Self {
        Self::with_keyring(roots, SystemKeyring)
    }
}

impl<'a, K> CatalogCredentials<'a, K> {
    const fn with_keyring(roots: &'a ConfigRoots, keyring: K) -> Self {
        Self {
            roots,
            keyring,
            session: OnceLock::new(),
        }
    }
}

impl<K: Keyring + Copy> CatalogCredentialLookup for CatalogCredentials<'_, K> {
    #[implements("FR-083-AC-1", "FR-083-AC-2", "FR-083-AC-5")]
    fn authorization(
        &self,
        source: &CatalogSource,
        reference: &CatalogCredentialRef,
    ) -> Result<CatalogAuthorization, CatalogError> {
        let root = admitted_root(self.roots.user());
        let current = registry(&root).list().map_err(|_| denied())?;
        let registered = current
            .iter()
            .find(|candidate| candidate.id() == source.id());
        if !authorizes_catalog(
            source,
            registered,
            reference,
            registered.and_then(private_reference),
        ) {
            return Err(denied());
        }
        let declaration = address(&root, source, reference).map_err(|error| unavailable(&error))?;
        let (pinned_root, session) = self
            .session
            .get_or_init(|| {
                Ok((
                    root.clone(),
                    session_for(self.roots, root.clone(), self.keyring)?,
                ))
            })
            .as_ref()
            .map_err(|_| denied())?;
        if pinned_root != &root {
            return Err(denied());
        }
        let resolved = session
            .resolve(&declaration, None)
            .map_err(|error| unavailable(&error))?
            .ok_or_else(denied)?;
        CatalogAuthorization::try_new(resolved.value.expose_secret())
    }
}

#[implements("FR-083-AC-2", "FR-083-AC-4")]
pub(crate) fn management_declaration(
    roots: &ConfigRoots,
    reference: &CatalogCredentialRef,
) -> Result<(Declaration, PathBuf), SecretsError> {
    let root = admitted_root(roots.user());
    let sources = registry(&root)
        .list()
        .map_err(|_| SecretsErrorCode::CatalogBindingDenied)?;
    let mut matches = sources
        .iter()
        .filter(|source| private_reference(source) == Some(reference));
    let source = matches
        .next()
        .ok_or(SecretsErrorCode::CatalogBindingDenied)?;
    if matches.next().is_some() {
        return Err(SecretsErrorCode::CatalogBindingDenied.into());
    }
    Ok((address(&root, source, reference)?, root))
}

fn private_reference(source: &CatalogSource) -> Option<&CatalogCredentialRef> {
    match source.location() {
        SourceLocation::Private { credential, .. } => credential.as_ref(),
        _ => None,
    }
}

fn address(
    root: &Path,
    source: &CatalogSource,
    reference: &CatalogCredentialRef,
) -> Result<Declaration, SecretsError> {
    let SourceLocation::Private { endpoint, .. } = source.location() else {
        return Err(SecretsErrorCode::CatalogBindingDenied.into());
    };
    Ok(Declaration::catalog(CatalogAddress::for_verified_source(
        root,
        source.id().as_str(),
        source.publisher().as_str(),
        endpoint.as_str(),
        reference.as_str(),
    )?))
}

fn denied() -> CatalogError {
    unavailable(&SecretsErrorCode::CatalogBindingDenied.into())
}

fn unavailable(error: &SecretsError) -> CatalogError {
    let message = "private catalog authorization is unavailable";
    let reason = error.code().as_str();
    match error.path() {
        None => CatalogError::new(CatalogErrorCode::CredentialUnavailable, message),
        Some(path) => CatalogError::new(
            CatalogErrorCode::CredentialUnavailable,
            format!("{message}: {error}"),
        )
        .with_context("path", path.display().to_string()),
    }
    .with_context("reason", reason)
}
