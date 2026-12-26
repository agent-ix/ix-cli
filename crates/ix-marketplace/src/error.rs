// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable diagnostics at marketplace catalog boundaries.

use std::collections::BTreeMap;

use thiserror::Error;

macro_rules! error_catalog {
    ($($(#[$doc:meta])* $variant:ident => $code:literal),+ $(,)?) => {
        /// Stable, machine-readable marketplace catalog diagnostics.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #[non_exhaustive]
        pub enum CatalogErrorCode {
            $($(#[$doc])* $variant),+
        }

        impl CatalogErrorCode {
            /// Returns the stable spelling of the code.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $code),+ }
            }

            /// Returns the catalog of known codes.
            #[must_use]
            pub const fn all() -> &'static [Self] {
                &[$(Self::$variant),+]
            }

            /// Finds the code with the given stable spelling.
            #[must_use]
            pub fn from_code(code: &str) -> Option<Self> {
                match code { $($code => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

error_catalog! {
    /// Source registration or selection is invalid.
    SourceInvalid => "catalog_source_invalid",
    /// No source is registered with the requested ID.
    SourceUnknown => "catalog_source_unknown",
    /// The declared publisher differs from the current source binding.
    PublisherMismatch => "catalog_publisher_mismatch",
    /// A V1 index failed schema or semantic validation.
    IndexInvalid => "catalog_index_invalid",
    /// The encoded catalog exceeded the read or write limit.
    IndexTooLarge => "catalog_index_too_large",
    /// A catalog locator could not be read.
    FetchFailed => "catalog_fetch_failed",
    /// The official catalog has no published index.
    SourceUnpublished => "catalog_source_unpublished",
    /// A catalog provider exceeded its deadline.
    FetchTimedOut => "catalog_fetch_timed_out",
    /// A supported Git executable or repository object format is unavailable.
    GitUnavailable => "catalog_git_unavailable",
    /// A private catalog's referenced authorization is unavailable.
    CredentialUnavailable => "catalog_credential_unavailable",
    /// A valid snapshot for this source is absent offline.
    OfflineCacheMiss => "offline_catalog_cache_miss",
    /// Explicit refresh was requested while offline.
    OfflineRefresh => "offline_catalog_refresh",
    /// The cached snapshot is unreadable or invalid.
    CacheInvalid => "cache_invalid",
    /// The persisted source registry cannot be read or validated.
    RegistryInvalid => "catalog_registry_invalid",
    /// The rollback reader cannot enforce this catalog decision.
    RollbackIncompatible => "rollback_incompatible",
    /// The catalog snapshot or generated index could not be published.
    WriteFailed => "catalog_write_failed",
    /// An exact selection names multiple publishers.
    ModuleAmbiguous => "module_ambiguous",
    /// An exact selection names more than one source for the same module.
    ResolutionConflict => "resolution_conflict",
    /// An exact selection does not match any entry.
    ModuleMissing => "module_missing",
    /// An exact selection has an invalid name or qualification.
    SelectionInvalid => "catalog_selection_invalid",
    /// No release satisfies the requested platform, version, digest or contributions.
    IncompatibleCandidate => "incompatible_candidate",
    /// The selected dependency graph is cyclic.
    DependencyCycle => "dependency_cycle",
    /// No root or another invalid resolution request was supplied.
    ResolutionRequestInvalid => "resolution_request_invalid",
    /// The resolver exhausted its graph or choice allowance.
    ResolutionLimit => "resolution_limit",
    /// A lockfile has invalid contents or belongs to another scope.
    ResolutionLockInvalid => "resolution_lock_invalid",
    /// A lockfile exceeds its encoded size limit.
    ResolutionLockTooLarge => "resolution_lock_too_large",
}

/// A marketplace error with a stable code and structured diagnostic context.
#[derive(Debug, Error)]
#[error("{message}")]
pub struct CatalogError {
    code: CatalogErrorCode,
    message: Box<str>,
    context: BTreeMap<String, String>,
}

impl CatalogError {
    /// Constructs a diagnostic for a marketplace operation or transport adapter.
    pub fn new(code: CatalogErrorCode, message: impl Into<Box<str>>) -> Self {
        Self {
            code,
            message: message.into(),
            context: BTreeMap::new(),
        }
    }

    /// Adds a diagnostic field without changing its stable condition.
    #[must_use]
    pub fn with_context(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.context.insert(key.into(), value.into());
        self
    }

    /// Returns the machine-readable condition.
    #[must_use]
    pub fn code(&self) -> CatalogErrorCode {
        self.code
    }

    /// Returns the structured diagnostic context.
    #[must_use]
    pub fn context(&self) -> &BTreeMap<String, String> {
        &self.context
    }
}
