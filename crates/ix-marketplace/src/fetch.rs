// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Transport port and bounded native readers for configured catalog sources (FR-072).

mod git;

pub use git::{MINIMUM_GIT, read_repository_head};

use std::time::Duration;

use ix_trace_rs::implements;
use ureq::http::{HeaderValue, Response, StatusCode};
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use url::Url;

use crate::index::index_too_large;
use crate::storage::{open_regular, read_bounded};
use crate::{
    CatalogCredentialRef, CatalogError, CatalogErrorCode, CatalogSource, HttpsEndpoint,
    INDEX_FILENAME, MAX_INDEX_BYTES, PackageLocation, PackageRelease, SourceLocation,
};

const GITHUB: &str = "https://github.com/";
/// Storage that a GitHub release answers with.
const RELEASE_ASSETS: &str = "https://release-assets.githubusercontent.com/";
/// Maximum raw bytes of one module package.
pub(crate) const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const PACKAGE_TIMEOUT: Duration = Duration::from_mins(20);
const MAX_AUTHORIZATION_BYTES: usize = 16 * 1024;

/// Reads only the index at a registered location. Offline search never calls this port.
pub trait CatalogFetcher {
    /// Returns the encoded index at `source` using the adapter's bound transport identity.
    ///
    /// # Errors
    /// Returns a typed catalog error if the source cannot be read.
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError>;
}

/// Reads one package beside a registered index or from a GitHub release.
pub trait PackageFetcher: CatalogFetcher {
    /// Returns the package at `location`, relative to the directory of the index.
    ///
    /// # Errors
    /// Returns `catalog_index_too_large` past `limit` bytes, or a typed read failure.
    fn fetch_package(
        &self,
        source: &CatalogSource,
        location: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError>;

    /// Returns the asset `name` of a public GitHub release, without any authorization.
    ///
    /// # Errors
    /// Returns `catalog_index_too_large` past `limit` bytes, or a typed read failure.
    fn fetch_release_asset(
        &self,
        release: &PackageRelease,
        name: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError>;
}

/// Authorization returned by an explicitly configured secret lookup.
pub struct CatalogAuthorization(HeaderValue);

impl CatalogAuthorization {
    /// Wraps a validated HTTP authorization value for one private catalog read.
    ///
    /// # Errors
    /// Returns `catalog_credential_unavailable` if the supplied value is an invalid header.
    pub fn try_new(value: &str) -> Result<Self, CatalogError> {
        if value.len() > MAX_AUTHORIZATION_BYTES || value.trim().is_empty() {
            return Err(credential_unavailable());
        }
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
    github: String,
    release_assets: String,
}

impl NativeFetcher<'_> {
    /// Creates a TLS-only reader with no redirects, proxy or ambient authorization.
    #[must_use]
    pub fn new() -> Self {
        Self::with_tls_config(TlsConfig::default())
    }

    /// Creates a reader with one explicit DER trust anchor for an admitted caller.
    /// Hostname verification, HTTPS-only requests and redirect refusal still apply.
    #[must_use]
    pub fn with_root_certificate(certificate: &[u8]) -> Self {
        let roots = RootCerts::new_with_certs(&[Certificate::from_der(certificate).to_owned()]);
        Self::with_tls_config(TlsConfig::builder().root_certs(roots).build())
    }

    fn with_tls_config(tls: TlsConfig) -> Self {
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(true)
            .timeout_global(Some(FETCH_TIMEOUT))
            .build();
        Self {
            https: config.into(),
            credentials: None,
            github: GITHUB.to_owned(),
            release_assets: RELEASE_ASSETS.to_owned(),
        }
    }

    /// Installs the host-provided private catalog credential lookup port.
    #[must_use]
    pub fn with_credentials(self, credentials: &dyn CatalogCredentialLookup) -> NativeFetcher<'_> {
        NativeFetcher {
            https: self.https,
            credentials: Some(credentials),
            github: self.github,
            release_assets: self.release_assets,
        }
    }

    #[implements("FR-072-AC-5")]
    fn authorization(
        &self,
        source: &CatalogSource,
    ) -> Result<Option<CatalogAuthorization>, CatalogError> {
        let SourceLocation::Private { credential, .. } = source.location() else {
            return Ok(None);
        };
        let reference = credential.as_ref().ok_or_else(credential_unavailable)?;
        let lookup = self.credentials.ok_or_else(credential_unavailable)?;
        lookup.authorization(source, reference).map(Some)
    }

    fn fetch_https(
        &self,
        source: &CatalogSource,
        url: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, HttpsFailure> {
        let authorization = self.authorization(source)?;
        read_body(self.get(url, authorization, timeout)?, limit)
    }

    fn get(
        &self,
        url: &str,
        authorization: Option<CatalogAuthorization>,
        timeout: Duration,
    ) -> Result<Response<ureq::Body>, CatalogError> {
        let mut request = self
            .https
            .get(url)
            .config()
            .timeout_global(Some(timeout))
            .build();
        if let Some(CatalogAuthorization(value)) = authorization {
            request = request.header("authorization", value);
        }
        request.call().map_err(|error| https_error(&error))
    }
}

/// Reads a successful response of at most `limit` bytes.
fn read_body(response: Response<ureq::Body>, limit: usize) -> Result<Vec<u8>, HttpsFailure> {
    if !response.status().is_success() {
        return Err(HttpsFailure::Status(response.status()));
    }
    let limit = u64::try_from(limit).map_err(|_| index_too_large())?;
    response
        .into_body()
        .into_with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|error| https_error(&error).into())
}

/// Why an HTTPS read returned no bytes.
enum HttpsFailure {
    /// The endpoint answered with a non-success status.
    Status(StatusCode),
    Catalog(CatalogError),
}

impl From<CatalogError> for HttpsFailure {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

impl From<HttpsFailure> for CatalogError {
    fn from(failure: HttpsFailure) -> Self {
        match failure {
            HttpsFailure::Status(status) => {
                fetch_failed("HTTPS catalog returned a non-success status")
                    .with_context("status", status.as_u16().to_string())
            }
            HttpsFailure::Catalog(error) => error,
        }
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
            SourceLocation::Official { endpoint } => self
                .fetch_https(source, endpoint.as_str(), MAX_INDEX_BYTES, FETCH_TIMEOUT)
                .map_err(|failure| match failure {
                    HttpsFailure::Status(StatusCode::NOT_FOUND) => CatalogError::new(
                        CatalogErrorCode::SourceUnpublished,
                        "the official catalog has no published index",
                    ),
                    failure => failure.into(),
                }),
            SourceLocation::Private { endpoint, .. } | SourceLocation::Https { endpoint } => {
                Ok(self.fetch_https(source, endpoint.as_str(), MAX_INDEX_BYTES, FETCH_TIMEOUT)?)
            }
            SourceLocation::Git {
                repository,
                revision,
            } => git::fetch(
                repository,
                revision,
                INDEX_FILENAME,
                MAX_INDEX_BYTES,
                FETCH_TIMEOUT,
            ),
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

impl PackageFetcher for NativeFetcher<'_> {
    #[implements("FR-116-AC-3")]
    fn fetch_package(
        &self,
        source: &CatalogSource,
        location: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        match source.location() {
            SourceLocation::Official { endpoint }
            | SourceLocation::Private { endpoint, .. }
            | SourceLocation::Https { endpoint } => {
                let url = package_url(endpoint, location)?;
                Ok(self.fetch_https(source, url.as_str(), limit, PACKAGE_TIMEOUT)?)
            }
            SourceLocation::Git {
                repository,
                revision,
            } => git::fetch(
                repository,
                revision,
                location.as_str(),
                limit,
                PACKAGE_TIMEOUT,
            ),
            SourceLocation::Local { .. } => Err(fetch_failed(
                "local packages are read from the index directory",
            )),
        }
    }

    #[implements("FR-116-AC-5", "FR-116-AC-6")]
    fn fetch_release_asset(
        &self,
        release: &PackageRelease,
        name: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        let url = format!(
            "{}{}/releases/download/{}/{}",
            self.github,
            release.repository(),
            release.tag(),
            name.as_str()
        );
        let answer = self.get(&url, None, FETCH_TIMEOUT)?;
        if !answer.status().is_redirection() {
            return Err(fetch_failed("GitHub has no such release asset")
                .with_context("status", answer.status().as_u16().to_string()));
        }
        // The address is a temporary permission, so no error can show it.
        let storage = answer
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .filter(|address| address.starts_with(&self.release_assets))
            .ok_or_else(|| fetch_failed("GitHub redirected outside its release storage"))?;
        Ok(read_body(self.get(storage, None, PACKAGE_TIMEOUT)?, limit)?)
    }
}

/// Resolves a validated locator beside the index, at the index's own origin.
fn package_url(endpoint: &HttpsEndpoint, location: &PackageLocation) -> Result<Url, CatalogError> {
    let index = Url::parse(endpoint.as_str())
        .map_err(|_| fetch_failed("the catalog endpoint is not a URL"))?;
    let package = index
        .join(location.as_str())
        .map_err(|_| fetch_failed("the package locator is not a relative path"))?;
    if package.origin() != index.origin() {
        return Err(fetch_failed("the package is outside the catalog origin"));
    }
    Ok(package)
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
    #![allow(clippy::panic, clippy::unwrap_used)]

    use std::cell::Cell;
    use std::io::{self, BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{MAX_AUTHORIZATION_BYTES, MAX_INDEX_BYTES, NativeFetcher};
    use crate::{
        CatalogAuthorization, CatalogCredentialLookup, CatalogCredentialRef, CatalogError,
        CatalogErrorCode, CatalogFetcher, CatalogIndex, CatalogSource, CatalogSourceId,
        HttpsEndpoint, PackageFetcher, PackageLocation, PackageRelease, PublisherId,
        SourceLocation,
    };
    use ix_trace_rs::trace;
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use rustls::{ServerConfig, ServerConnection, StreamOwned};
    #[cfg(unix)]
    use {
        crate::lifecycle::{
            ArtifactAccess, ArtifactLimits, ArtifactOrigin, ArtifactProvider, ArtifactRequest,
            CatalogArtifacts, LifecycleCode, verify_package_for_test,
        },
        crate::storage::Snapshot,
        crate::{CatalogCache, GitRevision, InstallScope, LocalCatalogPath, ResolutionLock},
        serde_json::json,
        sha2::{Digest, Sha256},
        std::path::Path,
    };

    const INDEX: &[u8] = include_bytes!("../tests/fixtures/alpha.json");
    const TLS_CA: &[u8] = include_bytes!("../tests/fixtures/loopback-ca.der");
    const TLS_CERT: &[u8] = include_bytes!("../tests/fixtures/loopback-server.der");
    const TLS_KEY: &[u8] = include_bytes!("../tests/fixtures/loopback-test-key.der");
    const FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);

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

    #[trace("FR-072-AC-3", "FR-072-AC-5")]
    #[test]
    fn native_https_reads_the_registered_target_with_source_bound_authorization() {
        let listener = loopback();
        let public = source(&listener, "/catalog/ix-index.json");
        let private = CatalogSource::new(
            public.id().clone(),
            public.publisher().clone(),
            SourceLocation::Private {
                endpoint: endpoint(&listener, "/catalog/ix-index.json"),
                credential: Some(
                    CatalogCredentialRef::try_new("marketplace/access-token").unwrap(),
                ),
            },
        );
        assert_eq!(
            native().fetch(&private).unwrap_err().code(),
            CatalogErrorCode::CredentialUnavailable
        );
        assert_no_request(&listener);
        let lookup = Lookup {
            source: &private,
            lookups: Cell::new(0),
        };
        let native = native().with_credentials(&lookup);
        let (bytes, request) = exchange(&listener, "200 OK", "", INDEX, || native.fetch(&private));
        assert!(request.starts_with("GET /catalog/ix-index.json HTTP/1.1\r\n"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("\r\nauthorization: bearer fixture\r\n")
        );
        assert_eq!(
            CatalogIndex::decode(&bytes.unwrap())
                .unwrap()
                .publisher()
                .as_str(),
            "alpha"
        );
        assert_eq!(lookup.lookups.get(), 1);
        let (bytes, request) = exchange(&listener, "200 OK", "", INDEX, || native.fetch(&public));
        assert_eq!(bytes.unwrap(), INDEX);
        assert!(!request.to_ascii_lowercase().contains("\r\nauthorization:"));
        assert_eq!(lookup.lookups.get(), 1);
    }

    #[trace("FR-072-AC-3")]
    #[test]
    fn native_https_refuses_a_redirect_and_rejects_an_oversized_body() {
        let listener = loopback();
        let source = source(&listener, "/registered");
        let redirect = format!(
            "Location: https://{}/forwarded\r\n",
            listener.local_addr().unwrap()
        );
        let native = native();
        let (result, request) = exchange(&listener, "302 Found", &redirect, b"", || {
            native.fetch(&source)
        });
        assert!(request.starts_with("GET /registered HTTP/1.1\r\n"));
        assert_eq!(result.unwrap_err().code(), CatalogErrorCode::FetchFailed);
        assert_no_request(&listener);

        let oversized = vec![b'x'; MAX_INDEX_BYTES + 1];
        let (result, request) = exchange(&listener, "200 OK", "", &oversized, || {
            native.fetch(&source)
        });
        assert!(request.starts_with("GET /registered HTTP/1.1\r\n"));
        assert_eq!(result.unwrap_err().code(), CatalogErrorCode::IndexTooLarge);
    }

    #[trace("FR-186-AC-3")]
    #[test]
    fn a_missing_index_is_unpublished_only_at_the_official_source() {
        let listener = loopback();
        let registered = source(&listener, "/ix-index.json");
        let official = CatalogSource::new(
            registered.id().clone(),
            registered.publisher().clone(),
            SourceLocation::Official {
                endpoint: endpoint(&listener, "/ix-index.json"),
            },
        );
        let native = native();
        for (source, status, code, context) in [
            (
                &official,
                "404 Not Found",
                CatalogErrorCode::SourceUnpublished,
                None,
            ),
            (
                &official,
                "503 Service Unavailable",
                CatalogErrorCode::FetchFailed,
                Some("503"),
            ),
            (
                &registered,
                "404 Not Found",
                CatalogErrorCode::FetchFailed,
                Some("404"),
            ),
        ] {
            let (result, _) = exchange(&listener, status, "", b"", || native.fetch(source));
            let error = result.unwrap_err();
            assert_eq!(error.code(), code);
            assert_eq!(error.context().get("status").map(String::as_str), context);
        }
    }

    #[trace("FR-116-AC-3")]
    #[test]
    fn private_packages_use_the_source_authorization_and_the_nested_locator() {
        let listener = loopback();
        let private = CatalogSource::new(
            CatalogSourceId::try_new("fixture").unwrap(),
            PublisherId::try_new("alpha").unwrap(),
            SourceLocation::Private {
                endpoint: endpoint(&listener, "/catalog/ix-index.json"),
                credential: Some(
                    CatalogCredentialRef::try_new("marketplace/access-token").unwrap(),
                ),
            },
        );
        let locator = PackageLocation::try_from("packages/tool.tar".to_owned()).unwrap();
        assert_eq!(
            native()
                .fetch_package(&private, &locator, 8)
                .unwrap_err()
                .code(),
            CatalogErrorCode::CredentialUnavailable
        );
        assert_no_request(&listener);
        let lookup = Lookup {
            source: &private,
            lookups: Cell::new(0),
        };
        let native = native().with_credentials(&lookup);
        let read = |limit| {
            exchange(&listener, "200 OK", "", b"package", || {
                native.fetch_package(&private, &locator, limit)
            })
        };
        let (bytes, request) = read(7);
        assert_eq!(bytes.unwrap(), b"package");
        assert!(request.starts_with("GET /catalog/packages/tool.tar HTTP/1.1\r\n"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("\r\nauthorization: bearer fixture\r\n")
        );
        assert_eq!(
            read(6).0.unwrap_err().code(),
            CatalogErrorCode::IndexTooLarge
        );
    }

    #[cfg(unix)]
    const TOOL: &str = r#"
manifest_version = 1
id = "alpha/tool"
version = "1.0.0"

[compatibility]
host = "^1.0"

[[commands]]
root = "tool"
routes = [
  { path = [], help = "Run", executable = { entrypoint = "bin/run", mode = "passthrough" } },
]
"#;

    #[cfg(unix)]
    fn package() -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for (path, bytes, mode) in [
            ("ix-module.toml", TOOL, 0o400),
            ("bin/run", "#!/bin/sh\n", 0o500),
        ] {
            let mut header = tar::Header::new_ustar();
            header.set_size(bytes.len().try_into().unwrap());
            header.set_mode(mode);
            archive
                .append_data(&mut header, path, bytes.as_bytes())
                .unwrap();
        }
        archive.into_inner().unwrap()
    }

    /// The index and lock that name one exact package.
    #[cfg(unix)]
    fn metadata(package: &[u8], scope: &InstallScope) -> (String, String) {
        let digest = format!("sha256:{}", hex::encode(Sha256::digest(package)));
        let contributions = json!([{"key": {"kind": "command", "name": "tool"}, "members": []}]);
        let index = json!({"schema_version": 1, "publisher": "alpha", "entries": [{
            "name": "tool", "version": "1.0.0", "contributions": ["command"],
            "release": {
                "artifacts": [{
                    "platform": "linux/x86_64", "digest": digest,
                    "location": "packages/tool-1.0.0.tar",
                }],
                "dependencies": [], "contributions": contributions,
            },
        }]});
        let lock = json!({
            "schema_version": 1, "scope": scope, "platform": "linux/x86_64",
            "roots": ["alpha/tool"], "artifacts": [{
                "artifact": {
                    "source": "fixture", "module": "alpha/tool", "version": "1.0.0",
                    "platform": "linux/x86_64", "digest": digest,
                },
                "dependencies": [], "contributions": contributions,
            }],
        });
        (index.to_string(), lock.to_string())
    }

    #[cfg(unix)]
    #[trace("FR-116-AC-3")]
    #[test]
    fn remote_package_verification_accepts_only_locked_bytes_from_the_registered_origin() {
        let listener = loopback();
        let sources = [source(&listener, "/catalog/ix-index.json")];
        let package = package();
        let temporary = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(temporary.path()).unwrap();
        let (index, lock) = metadata(&package, &scope);
        let cache = CatalogCache::new(temporary.path().join("cache"));
        let fetcher = native();
        let staging = tempfile::tempdir_in(temporary.path()).unwrap();
        let lock = ResolutionLock::decode(lock.as_bytes(), &scope).unwrap();
        let request = ArtifactRequest {
            scope: &scope,
            identity: lock.artifacts().first().unwrap().identity(),
            origin: &ArtifactOrigin::Catalog,
        };
        let limits = ArtifactLimits::default();
        let verify = |access| {
            let artifacts = CatalogArtifacts::new(&sources, &cache, &fetcher, limits, access);
            artifacts
                .release(request, access)
                .and_then(|_| artifacts.open(request, access))
                .and_then(|reader| {
                    verify_package_for_test(
                        staging.path(),
                        reader,
                        &request.identity.digest,
                        limits,
                    )
                })
                .map_err(|error| error.code())
        };

        assert_eq!(
            verify(ArtifactAccess::Offline),
            Err(LifecycleCode::ReleaseMetadataUnavailable)
        );
        cache
            .publish(&mut Snapshot::new(
                sources.first().unwrap(),
                1,
                CatalogIndex::decode(index.as_bytes()).unwrap(),
            ))
            .unwrap();
        assert_eq!(
            verify(ArtifactAccess::Offline),
            Err(LifecycleCode::OfflineArtifactMissing)
        );
        assert_no_request(&listener);

        let redirect = format!(
            "Location: https://{}/catalog/elsewhere.tar\r\n",
            listener.local_addr().unwrap()
        );
        let mut altered = package.clone();
        *altered.get_mut(600).unwrap() ^= 1;
        let served = ("200 OK", "", index.as_bytes());
        for (response, expected) in [
            (
                ("302 Found", redirect.as_str(), &b""[..]),
                Err(LifecycleCode::ArtifactUnavailable),
            ),
            (
                ("404 Not Found", "", b"absent"),
                Err(LifecycleCode::ArtifactUnavailable),
            ),
            (
                ("200 OK", "", altered.as_slice()),
                Err(LifecycleCode::ArtifactMismatch),
            ),
            (("200 OK", "", package.as_slice()), Ok(())),
        ] {
            let (result, requests) = exchanges(&listener, &[served, response], || {
                verify(ArtifactAccess::Online)
            });
            assert_eq!(result, expected);
            assert!(std::fs::read_dir(staging.path()).unwrap().next().is_none());
            assert!(
                requests
                    .first()
                    .unwrap()
                    .starts_with("GET /catalog/ix-index.json HTTP/1.1\r\n")
            );
            assert!(
                requests
                    .last()
                    .unwrap()
                    .starts_with("GET /catalog/packages/tool-1.0.0.tar HTTP/1.1\r\n")
            );
            assert_no_request(&listener);
        }
        assert_eq!(
            verify(ArtifactAccess::Offline),
            Err(LifecycleCode::OfflineArtifactMissing)
        );
        assert_no_request(&listener);
    }

    /// A source whose index names the GitHub release `alpha/tools` at `v1.0.0`.
    #[cfg(unix)]
    struct Released {
        index: String,
        native: NativeFetcher<'static>,
    }

    #[cfg(unix)]
    impl CatalogFetcher for Released {
        fn fetch(&self, _: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
            Ok(self.index.clone().into_bytes())
        }
    }

    #[cfg(unix)]
    impl PackageFetcher for Released {
        fn fetch_package(
            &self,
            _: &CatalogSource,
            _: &PackageLocation,
            _: usize,
        ) -> Result<Vec<u8>, CatalogError> {
            panic!("a package in a GitHub release was requested from the source")
        }

        fn fetch_release_asset(
            &self,
            release: &PackageRelease,
            name: &PackageLocation,
            limit: usize,
        ) -> Result<Vec<u8>, CatalogError> {
            self.native.fetch_release_asset(release, name, limit)
        }
    }

    #[cfg(unix)]
    fn released(package: &[u8], scope: &InstallScope) -> (String, ResolutionLock) {
        let (index, lock) = metadata(package, scope);
        let mut index: serde_json::Value = serde_json::from_str(&index).unwrap();
        let release = index.pointer_mut("/entries/0/release").unwrap();
        *release.pointer_mut("/artifacts/0/location").unwrap() = json!("tool-1.0.0.tar");
        release.as_object_mut().unwrap().insert(
            "packages".to_owned(),
            json!({"repository": "alpha/tools", "tag": "v1.0.0"}),
        );
        (
            index.to_string(),
            ResolutionLock::decode(lock.as_bytes(), scope).unwrap(),
        )
    }

    /// GitHub and its release storage as two paths of one loopback server.
    fn github(listener: &TcpListener) -> NativeFetcher<'static> {
        let address = listener.local_addr().unwrap();
        NativeFetcher {
            github: format!("https://{address}/github/"),
            release_assets: format!("https://{address}/storage/"),
            ..native()
        }
    }

    const ASSET: &str = "GET /github/alpha/tools/releases/download/v1.0.0/tool-1.0.0.tar HTTP/1.1";

    #[cfg(unix)]
    fn install(
        source: CatalogSource,
        fetcher: &Released,
        bundle: Option<&Path>,
        lock: &ResolutionLock,
        access: ArtifactAccess,
    ) -> Result<(), LifecycleCode> {
        let temporary = tempfile::tempdir().unwrap();
        let mut cache = CatalogCache::new(temporary.path().join("cache"));
        if let Some(bundle) = bundle {
            cache = cache.with_bundle(bundle);
        }
        let sources = [source];
        let limits = ArtifactLimits::default();
        let artifacts = CatalogArtifacts::new(&sources, &cache, fetcher, limits, access);
        let identity = lock.artifacts().first().unwrap().identity();
        let request = ArtifactRequest {
            scope: &lock.scope(),
            identity,
            origin: &ArtifactOrigin::Catalog,
        };
        artifacts
            .open(request, access)
            .and_then(|reader| {
                verify_package_for_test(temporary.path(), reader, &identity.digest, limits)
            })
            .map_err(|error| error.code())
    }

    #[cfg(unix)]
    #[trace("FR-116-AC-5")]
    #[test]
    fn every_kind_of_source_reads_a_github_release_without_authorization() {
        let listener = loopback();
        let directory = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(directory.path()).unwrap();
        let package = package();
        let (index, lock) = released(&package, &scope);
        let path = directory.path().join("ix-index.json");
        std::fs::write(&path, &index).unwrap();
        let endpoint = || endpoint(&listener, "/catalog/ix-index.json");
        let locations = [
            SourceLocation::Official {
                endpoint: endpoint(),
            },
            SourceLocation::Private {
                endpoint: endpoint(),
                credential: Some(
                    CatalogCredentialRef::try_new("marketplace/access-token").unwrap(),
                ),
            },
            SourceLocation::Https {
                endpoint: endpoint(),
            },
            SourceLocation::Git {
                repository: endpoint(),
                revision: GitRevision::try_new(&"a".repeat(40)).unwrap(),
            },
            SourceLocation::Local {
                path: LocalCatalogPath::try_new(&path).unwrap(),
            },
        ];
        let fetcher = Released {
            index,
            native: github(&listener),
        };
        let address = listener.local_addr().unwrap();
        let redirect = format!("Location: https://{address}/storage/file?signature=secret\r\n");
        for location in locations {
            let source = CatalogSource::new(
                CatalogSourceId::try_new("fixture").unwrap(),
                PublisherId::try_new("alpha").unwrap(),
                location,
            );
            let (result, requests) = exchanges(
                &listener,
                &[
                    ("302 Found", redirect.as_str(), &b""[..]),
                    ("200 OK", "", package.as_slice()),
                ],
                || install(source, &fetcher, None, &lock, ArtifactAccess::Online),
            );
            assert_eq!(result, Ok(()));
            let [first, second] = requests.as_slice() else {
                panic!("{requests:?}");
            };
            assert!(first.starts_with(ASSET), "{first}");
            assert!(second.starts_with("GET /storage/file?signature=secret HTTP/1.1"));
            for request in [first, second] {
                assert!(!request.to_ascii_lowercase().contains("authorization"));
            }
            assert_no_request(&listener);
        }
    }

    #[cfg(unix)]
    #[trace("FR-116-AC-6")]
    #[test]
    fn a_github_release_answers_with_one_redirect_to_its_storage_only() {
        let listener = loopback();
        let directory = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(directory.path()).unwrap();
        let package = package();
        let (index, lock) = released(&package, &scope);
        let fetcher = Released {
            index,
            native: github(&listener),
        };
        let address = listener.local_addr().unwrap();
        let to = |target: &str| format!("Location: {target}\r\n");
        let storage = to(&format!("https://{address}/storage/file?signature=secret"));
        let release = PackageRelease::try_new("alpha/tools", "v1.0.0").unwrap();
        let name = PackageLocation::try_from("tool-1.0.0.tar".to_owned()).unwrap();
        let mut altered = package.clone();
        *altered.get_mut(600).unwrap() ^= 1;
        let unavailable = Err(LifecycleCode::ArtifactUnavailable);
        let found = ("302 Found", storage.as_str(), &b""[..]);

        let elsewhere = [
            to(&format!("https://{address}/other/file?signature=secret")),
            to(&format!(
                "https://{address}/storage.other/file?signature=secret"
            )),
            to(&format!("http://{address}/storage/file?signature=secret")),
            to("/storage/file?signature=secret"),
            String::new(),
        ];
        let mut cases: Vec<(Vec<Response<'_>>, _)> = elsewhere
            .iter()
            .map(|headers| (vec![("302 Found", headers.as_str(), &b""[..])], unavailable))
            .collect();
        cases.extend([
            (vec![("404 Not Found", "", &b""[..])], unavailable),
            (vec![("200 OK", "", package.as_slice())], unavailable),
            (vec![found, found], unavailable),
            (vec![found, ("403 Forbidden", "", b"")], unavailable),
            (
                vec![found, ("200 OK", "", altered.as_slice())],
                Err(LifecycleCode::ArtifactMismatch),
            ),
        ]);
        for (responses, expected) in cases {
            let source = source(&listener, "/catalog/ix-index.json");
            let (result, _) = exchanges(&listener, &responses, || {
                install(source, &fetcher, None, &lock, ArtifactAccess::Online)
            });
            assert_eq!(result, expected, "{responses:?}");
            assert_no_request(&listener);

            if expected == unavailable {
                let (result, _) = exchanges(&listener, &responses, || {
                    fetcher.native.fetch_release_asset(&release, &name, 1024)
                });
                let error = result.unwrap_err();
                let shown = format!("{error} {error:?} {:?}", error.context());
                assert!(!shown.contains("secret"), "{shown}");
            }
        }

        let limited = [found, ("200 OK", "", b"package")];
        for (limit, expected) in [(7, Ok(())), (6, Err(CatalogErrorCode::IndexTooLarge))] {
            let (result, _) = exchanges(&listener, &limited, || {
                fetcher.native.fetch_release_asset(&release, &name, limit)
            });
            assert_eq!(result.map(|_| ()).map_err(|error| error.code()), expected);
        }
    }

    #[cfg(unix)]
    #[trace("FR-116-AC-7")]
    #[test]
    fn a_package_beside_a_local_or_bundled_index_precedes_its_github_release() {
        let listener = loopback();
        let directory = tempfile::tempdir().unwrap();
        let scope = InstallScope::user(directory.path()).unwrap();
        let package = package();
        let (index, lock) = released(&package, &scope);
        let path = directory.path().join("ix-index.json");
        let file = directory.path().join("tool-1.0.0.tar");
        std::fs::write(&path, &index).unwrap();
        let fetcher = Released {
            index,
            native: github(&listener),
        };
        let address = listener.local_addr().unwrap();
        let storage = format!("Location: https://{address}/storage/file\r\n");
        let answers = [
            ("302 Found", storage.as_str(), &b""[..]),
            ("200 OK", "", package.as_slice()),
        ];
        let source = |location| {
            CatalogSource::new(
                CatalogSourceId::try_new("fixture").unwrap(),
                PublisherId::try_new("alpha").unwrap(),
                location,
            )
        };
        let local = source(SourceLocation::Local {
            path: LocalCatalogPath::try_new(&path).unwrap(),
        });
        let official = source(SourceLocation::Official {
            endpoint: endpoint(&listener, "/catalog/ix-index.json"),
        });
        let mut altered = package.clone();
        *altered.get_mut(600).unwrap() ^= 1;
        for (source, bundle) in [(local, None), (official, Some(directory.path()))] {
            let run = |access| install(source.clone(), &fetcher, bundle, &lock, access);
            assert_eq!(
                run(ArtifactAccess::Offline),
                Err(LifecycleCode::OfflineArtifactMissing)
            );
            assert_no_request(&listener);
            let (result, requests) = exchanges(&listener, &answers, || run(ArtifactAccess::Online));
            assert_eq!(result, Ok(()));
            assert!(requests.first().unwrap().starts_with(ASSET));

            for access in [ArtifactAccess::Offline, ArtifactAccess::Online] {
                std::fs::write(&file, &package).unwrap();
                assert_eq!(run(access), Ok(()));
                std::fs::write(&file, &altered).unwrap();
                assert_eq!(run(access), Err(LifecycleCode::ArtifactMismatch));
                std::fs::remove_file(&file).unwrap();
                std::os::unix::fs::symlink("/dev/null", &file).unwrap();
                assert!(run(access).is_err());
                std::fs::remove_file(&file).unwrap();
                assert_no_request(&listener);
            }
        }
    }

    fn native<'a>() -> NativeFetcher<'a> {
        NativeFetcher::with_root_certificate(TLS_CA)
    }

    #[test]
    fn authorization_header_is_bounded_and_rejects_control_characters() {
        assert!(CatalogAuthorization::try_new(&"a".repeat(MAX_AUTHORIZATION_BYTES)).is_ok());
        for value in [
            " ".to_owned(),
            "a\r\nb".to_owned(),
            "a".repeat(MAX_AUTHORIZATION_BYTES + 1),
        ] {
            let error = CatalogAuthorization::try_new(&value).err().unwrap();
            assert_eq!(error.code(), CatalogErrorCode::CredentialUnavailable);
            assert!(!error.to_string().contains(&value) || value.trim().is_empty());
        }
    }

    fn loopback() -> TcpListener {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }

    fn source(listener: &TcpListener, route: &str) -> CatalogSource {
        CatalogSource::new(
            CatalogSourceId::try_new("fixture").unwrap(),
            PublisherId::try_new("alpha").unwrap(),
            SourceLocation::Https {
                endpoint: endpoint(listener, route),
            },
        )
    }

    fn endpoint(listener: &TcpListener, route: &str) -> HttpsEndpoint {
        HttpsEndpoint::try_new(&format!(
            "https://{}{route}",
            listener.local_addr().unwrap()
        ))
        .unwrap()
    }

    fn assert_no_request(listener: &TcpListener) {
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    fn exchange<T>(
        listener: &TcpListener,
        status: &str,
        headers: &str,
        body: &[u8],
        fetch: impl FnOnce() -> T,
    ) -> (T, String) {
        let (result, mut requests) = exchanges(listener, &[(status, headers, body)], fetch);
        (result, requests.remove(0))
    }

    /// Status, header lines and body.
    type Response<'a> = (&'a str, &'a str, &'a [u8]);

    /// Answers exactly the given requests while `fetch` runs.
    fn exchanges<T>(
        listener: &TcpListener,
        responses: &[Response<'_>],
        fetch: impl FnOnce() -> T,
    ) -> (T, Vec<String>) {
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                responses
                    .iter()
                    .map(|(status, headers, body)| serve(listener, status, headers, body))
                    .collect::<io::Result<Vec<_>>>()
            });
            (fetch(), server.join().unwrap().unwrap())
        })
    }

    fn serve(
        listener: &TcpListener,
        status: &str,
        headers: &str,
        body: &[u8],
    ) -> io::Result<String> {
        let deadline = Instant::now() + FIXTURE_TIMEOUT;
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::park_timeout(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        };
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(Some(FIXTURE_TIMEOUT))?;
        socket.set_write_timeout(Some(FIXTURE_TIMEOUT))?;
        let config = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(TLS_CERT)],
            PrivatePkcs8KeyDer::from(TLS_KEY).into(),
        )
        .unwrap();
        let conn = ServerConnection::new(Arc::new(config)).unwrap();
        let mut tls = StreamOwned::new(conn, socket);
        let mut reader = BufReader::new(&mut tls);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            if reader.read_line(&mut request)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        write!(
            tls,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
            body.len()
        )?;
        let sent = tls.write_all(body).and_then(|()| tls.flush());
        if body.len() <= MAX_INDEX_BYTES {
            sent?;
        }
        Ok(request)
    }
}
