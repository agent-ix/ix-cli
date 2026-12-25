// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Transport port and bounded native readers for configured catalog sources (FR-072).

mod git;

use std::time::Duration;

use ix_trace_rs::implements;
use ureq::http::HeaderValue;

use crate::index::index_too_large;
use crate::storage::{open_regular, read_bounded};
use crate::{
    CatalogCredentialRef, CatalogError, CatalogErrorCode, CatalogSource, HttpsEndpoint,
    MAX_INDEX_BYTES, SourceLocation,
};

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Reads only the index at a registered location. Offline search never calls this port.
pub trait CatalogFetcher {
    /// Returns the encoded index at `source` using the adapter's bound transport identity.
    ///
    /// # Errors
    /// Returns a typed catalog error if the source cannot be read.
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError>;
}

/// Authorization returned by an explicitly configured secret lookup.
pub struct CatalogAuthorization(HeaderValue);

impl CatalogAuthorization {
    /// Wraps a validated HTTP authorization value for one private catalog read.
    ///
    /// # Errors
    /// Returns `catalog_credential_unavailable` if the supplied value is an invalid header.
    pub fn try_new(value: &str) -> Result<Self, CatalogError> {
        let mut header = HeaderValue::from_str(value).map_err(|_| credential_unavailable())?;
        header.set_sensitive(true);
        Ok(Self(header))
    }
}

/// Looks up a private catalog's source-bound secret through the host's credential backend.
pub trait CatalogCredentialLookup {
    /// Returns authorization only if the reference is permitted for the exact source.
    ///
    /// # Errors
    /// Returns a typed failure when a reference is missing, inaccessible or refused.
    fn authorization(
        &self,
        source: &CatalogSource,
        reference: &CatalogCredentialRef,
    ) -> Result<CatalogAuthorization, CatalogError>;
}

/// Native HTTPS, pinned Git and local file catalog reads.
pub struct NativeFetcher<'a> {
    https: ureq::Agent,
    credentials: Option<&'a dyn CatalogCredentialLookup>,
}

impl<'a> NativeFetcher<'a> {
    /// Creates a TLS-only reader with no redirects, proxy or ambient authorization.
    #[must_use]
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(true)
            .timeout_global(Some(FETCH_TIMEOUT))
            .build();
        Self {
            https: config.into(),
            credentials: None,
        }
    }

    /// Installs the host-provided private catalog credential lookup port.
    #[must_use]
    pub fn with_credentials(mut self, credentials: &'a dyn CatalogCredentialLookup) -> Self {
        self.credentials = Some(credentials);
        self
    }

    #[implements("FR-072-AC-5")]
    fn authorization(
        &self,
        source: &CatalogSource,
    ) -> Result<Option<CatalogAuthorization>, CatalogError> {
        let SourceLocation::Private {
            credential: Some(reference),
            ..
        } = source.location()
        else {
            return Ok(None);
        };
        let lookup = self.credentials.ok_or_else(credential_unavailable)?;
        lookup.authorization(source, reference).map(Some)
    }

    fn fetch_https(
        &self,
        source: &CatalogSource,
        endpoint: &HttpsEndpoint,
    ) -> Result<Vec<u8>, CatalogError> {
        let mut request = self.https.get(endpoint.as_str());
        if let Some(CatalogAuthorization(value)) = self.authorization(source)? {
            request = request.header("authorization", value);
        }
        let response = request.call().map_err(|error| https_error(&error))?;
        if !response.status().is_success() {
            return Err(fetch_failed("HTTPS catalog returned a non-success status")
                .with_context("status", response.status().as_u16().to_string()));
        }
        let limit = u64::try_from(MAX_INDEX_BYTES).map_err(|_| index_too_large())?;
        response
            .into_body()
            .into_with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|error| https_error(&error))
    }
}

impl Default for NativeFetcher<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl CatalogFetcher for NativeFetcher<'_> {
    #[implements("FR-072-AC-3")]
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        match source.location() {
            SourceLocation::Official { endpoint }
            | SourceLocation::Private { endpoint, .. }
            | SourceLocation::Https { endpoint } => self.fetch_https(source, endpoint),
            SourceLocation::Git {
                repository,
                revision,
            } => git::fetch(repository, revision),
            SourceLocation::Local { path } => {
                let file = open_regular(path.as_path()).map_err(|error| {
                    fetch_failed("could not open local catalog")
                        .with_context("io", error.kind().to_string())
                })?;
                read_bounded(file, MAX_INDEX_BYTES)
            }
        }
    }
}

fn timed_out(transport: &str) -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::FetchTimedOut,
        "catalog source exceeded the read deadline",
    )
    .with_context("transport", transport)
}

fn fetch_failed(message: &str) -> CatalogError {
    CatalogError::new(CatalogErrorCode::FetchFailed, message)
}

fn credential_unavailable() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::CredentialUnavailable,
        "private catalog authorization is unavailable",
    )
}

fn https_error(error: &ureq::Error) -> CatalogError {
    match error {
        ureq::Error::Timeout(_) => timed_out("HTTPS"),
        ureq::Error::BodyExceedsLimit(_) => index_too_large(),
        _ => fetch_failed("could not read HTTPS catalog"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::{FETCH_TIMEOUT, NativeFetcher};
    use crate::{
        CatalogAuthorization, CatalogCredentialLookup, CatalogCredentialRef, CatalogError,
        CatalogErrorCode, CatalogFetcher, CatalogSource, CatalogSourceId, HttpsEndpoint,
        PublisherId, SourceLocation,
    };

    struct Lookup<'a> {
        source: &'a CatalogSource,
        lookups: Cell<usize>,
    }

    impl CatalogCredentialLookup for Lookup<'_> {
        fn authorization(
            &self,
            source: &CatalogSource,
            reference: &CatalogCredentialRef,
        ) -> Result<CatalogAuthorization, CatalogError> {
            assert_eq!(source, self.source);
            assert_eq!(reference.as_str(), "marketplace/access-token");
            self.lookups.set(self.lookups.get() + 1);
            CatalogAuthorization::try_new("Bearer fixture")
        }
    }

    /// Trace: FR-072-AC-3, FR-072-AC-5
    #[test]
    #[allow(clippy::unwrap_used)]
    fn https_transport_disables_redirects_and_uses_only_bound_authorization() {
        let native = NativeFetcher::new();
        let config = native.https.config();
        assert!(config.https_only());
        assert_eq!(config.max_redirects(), 0);
        assert!(config.max_redirects_will_error());
        assert!(config.proxy().is_none());
        assert_eq!(config.timeouts().global, Some(FETCH_TIMEOUT));

        let id = CatalogSourceId::try_new("private").unwrap();
        let publisher = PublisherId::try_new("fixture").unwrap();
        let endpoint = HttpsEndpoint::try_new("https://private.example.test/").unwrap();
        let private = CatalogSource::new(
            id.clone(),
            publisher.clone(),
            SourceLocation::Private {
                endpoint: endpoint.clone(),
                credential: Some(
                    CatalogCredentialRef::try_new("marketplace/access-token").unwrap(),
                ),
            },
        );
        let public = CatalogSource::new(id, publisher, SourceLocation::Https { endpoint });
        assert_eq!(
            native.fetch(&private).unwrap_err().code(),
            CatalogErrorCode::CredentialUnavailable
        );
        let lookup = Lookup {
            source: &private,
            lookups: Cell::new(0),
        };
        let native = native.with_credentials(&lookup);
        assert!(native.authorization(&public).unwrap().is_none());
        assert_eq!(lookup.lookups.get(), 0);
        let header = native.authorization(&private).unwrap().unwrap();
        assert!(header.0.is_sensitive());
        assert_eq!(lookup.lookups.get(), 1);
    }
}
