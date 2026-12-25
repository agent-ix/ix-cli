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
    CatalogError, CatalogErrorCode, CatalogSource, HttpsEndpoint, MAX_INDEX_BYTES, SourceLocation,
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

/// Native HTTPS, pinned Git and local file catalog reads.
pub struct NativeFetcher {
    https: ureq::Agent,
    authorization: Vec<(CatalogSource, HeaderValue)>,
}

impl NativeFetcher {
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
            authorization: Vec::new(),
        }
    }

    /// Associates an explicitly supplied HTTP authorization header with a private source.
    /// The value is retained in memory and applies only to the same registration.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` for non-private sources or invalid header values.
    pub fn with_private_authorization(
        mut self,
        source: &CatalogSource,
        header: &str,
    ) -> Result<Self, CatalogError> {
        if !matches!(source.location(), SourceLocation::Private { .. }) {
            return Err(CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "authorization requires a private HTTPS catalog",
            ));
        }
        let mut value = HeaderValue::from_str(header).map_err(|_| {
            CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "invalid private catalog authorization header",
            )
        })?;
        value.set_sensitive(true);
        self.authorization
            .retain(|(registered, _)| registered != source);
        self.authorization.push((source.clone(), value));
        Ok(self)
    }

    fn fetch_https(
        &self,
        source: &CatalogSource,
        endpoint: &HttpsEndpoint,
    ) -> Result<Vec<u8>, CatalogError> {
        let mut request = self.https.get(endpoint.as_str());
        if let Some((_, value)) = self
            .authorization
            .iter()
            .find(|(registered, _)| registered == source)
        {
            request = request.header("authorization", value.clone());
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

impl Default for NativeFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl CatalogFetcher for NativeFetcher {
    #[implements("FR-072-AC-3")]
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        match source.location() {
            SourceLocation::Official { endpoint }
            | SourceLocation::Private { endpoint }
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

fn https_error(error: &ureq::Error) -> CatalogError {
    match error {
        ureq::Error::Timeout(_) => timed_out("HTTPS"),
        ureq::Error::BodyExceedsLimit(_) => index_too_large(),
        _ => fetch_failed("could not read HTTPS catalog"),
    }
}

#[cfg(test)]
mod tests {
    use super::{FETCH_TIMEOUT, NativeFetcher};
    use crate::{
        CatalogErrorCode, CatalogSource, CatalogSourceId, HttpsEndpoint, PublisherId,
        SourceLocation,
    };

    /// Trace: FR-072-AC-3
    #[test]
    #[allow(clippy::indexing_slicing, clippy::unwrap_used)]
    fn https_transport_disables_redirects_and_uses_only_bound_authorization() {
        let native = NativeFetcher::new();
        let config = native.https.config();
        assert!(config.https_only());
        assert_eq!(config.max_redirects(), 0);
        assert!(config.max_redirects_will_error());
        assert!(config.proxy().is_none());
        assert_eq!(config.timeouts().global, Some(FETCH_TIMEOUT));
        assert!(native.authorization.is_empty());

        let id = CatalogSourceId::try_new("private").unwrap();
        let publisher = PublisherId::try_new("fixture").unwrap();
        let endpoint = HttpsEndpoint::try_new("https://private.example.test/").unwrap();
        let private = CatalogSource::new(
            id.clone(),
            publisher.clone(),
            SourceLocation::Private {
                endpoint: endpoint.clone(),
            },
        );
        let public = CatalogSource::new(id, publisher, SourceLocation::Https { endpoint });
        assert_eq!(
            NativeFetcher::new()
                .with_private_authorization(&public, "Bearer fixture")
                .err()
                .unwrap()
                .code(),
            CatalogErrorCode::SourceInvalid
        );
        let native = native
            .with_private_authorization(&private, "Bearer fixture")
            .unwrap();
        assert_eq!(native.authorization[0].0, private);
        assert!(native.authorization[0].1.is_sensitive());
    }
}
