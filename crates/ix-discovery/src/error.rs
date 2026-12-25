// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable discovery diagnostics (FR-091 and FR-092).

/// Conditions a discovery caller can distinguish without parsing a message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryErrorCode {
    /// A deployment identity or annotation is malformed.
    InvalidMetadata,
    /// No chart metadata was available for the requested organization offline.
    OfflineCacheMiss,
    /// The chart snapshot cannot be read as valid metadata.
    InvalidCache,
    /// A fetched chart snapshot could not be published.
    CacheWrite,
    /// The registry credential is missing or unusable.
    CredentialUnavailable,
    /// A registry endpoint denied access.
    Authentication,
    /// A registry endpoint could not provide usable metadata.
    FetchFailed,
    /// The discovery request exceeded a resource limit.
    DiscoveryLimit,
    /// No deployable matched the selector.
    Missing,
    /// Multiple deployables matched the selector.
    Ambiguous,
    /// A source relevant to selection could not supply its catalog snapshot.
    IncompleteCatalog,
    /// The requested marketplace server has no current activation.
    Inactive,
    /// The marketplace binding is stale or does not match the request.
    ActivationMismatch,
}

impl DiscoveryErrorCode {
    /// Returns all stable discovery codes.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::InvalidMetadata,
            Self::OfflineCacheMiss,
            Self::InvalidCache,
            Self::CacheWrite,
            Self::CredentialUnavailable,
            Self::Authentication,
            Self::FetchFailed,
            Self::DiscoveryLimit,
            Self::Missing,
            Self::Ambiguous,
            Self::IncompleteCatalog,
            Self::Inactive,
            Self::ActivationMismatch,
        ]
    }

    /// Returns the code recognized by the host and machine consumers.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidMetadata => "discovery_metadata_invalid",
            Self::OfflineCacheMiss => "discovery_offline_cache_miss",
            Self::InvalidCache => "discovery_cache_invalid",
            Self::CacheWrite => "discovery_cache_write_failed",
            Self::CredentialUnavailable => "discovery_credential_unavailable",
            Self::Authentication => "discovery_authentication_failed",
            Self::FetchFailed => "discovery_fetch_failed",
            Self::DiscoveryLimit => "discovery_limit",
            Self::Missing => "deployable_missing",
            Self::Ambiguous => "deployable_ambiguous",
            Self::IncompleteCatalog => "discovery_catalog_incomplete",
            Self::Inactive => "module_inactive",
            Self::ActivationMismatch => "activation_stale",
        }
    }

    /// Looks up a recognized diagnostic code.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|kind| kind.as_str() == code)
    }
}

/// A discovery error carrying a safe, stable diagnostic.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct DiscoveryError {
    code: DiscoveryErrorCode,
    message: Box<str>,
}

impl DiscoveryError {
    /// Creates a diagnostic. The caller supplies text safe for operator output.
    #[must_use]
    pub fn new(code: DiscoveryErrorCode, message: impl Into<Box<str>>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Returns the stable error category.
    #[must_use]
    pub const fn code(&self) -> DiscoveryErrorCode {
        self.code
    }
}

pub(crate) fn invalid(message: &'static str) -> DiscoveryError {
    DiscoveryError::new(DiscoveryErrorCode::InvalidMetadata, message)
}
