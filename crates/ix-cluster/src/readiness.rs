// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Authenticated HTTPS readiness for the verified kind kubeconfig.

use std::error::Error as StdError;
use std::io::{self, Read as _};
use std::iter;
use std::net::SocketAddr;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_trace_rs::implements;
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Certificate, Identity, StatusCode, redirect, retry};
use serde::Deserialize;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{ApiReadiness, Error, ErrorCode};

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct InlineCredentials<'a> {
    token: Option<&'a str>,
    client_certificate_data: Option<&'a str>,
    client_key_data: Option<&'a str>,
}

enum Principal<'a> {
    Bearer(&'a str),
    Certificate { chain: &'a str, key: &'a str },
}

impl<'a> Principal<'a> {
    fn read(user: &'a Value) -> Result<Self, Error> {
        let credentials = InlineCredentials::deserialize(user).map_err(|_| auth_unsupported())?;
        match credentials {
            InlineCredentials {
                token: Some(token),
                client_certificate_data: None,
                client_key_data: None,
            } if !token.is_empty()
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte)) =>
            {
                Ok(Self::Bearer(token))
            }
            InlineCredentials {
                token: None,
                client_certificate_data: Some(chain),
                client_key_data: Some(key),
            } if !chain.is_empty() && !key.is_empty() => Ok(Self::Certificate { chain, key }),
            _ => Err(auth_unsupported()),
        }
    }
}

pub(crate) fn verify_auth(user: &Value) -> Result<(), Error> {
    Principal::read(user).map(|_| ())
}

#[implements("FR-068-AC-4")]
pub(crate) fn probe(
    endpoint: SocketAddr,
    ca_data: &str,
    user: &Value,
    timeout: Duration,
) -> Result<ApiReadiness, Error> {
    let (client, authorization) = authorized_client(ca_data, user, timeout)?;
    let mut request = client.get(format!("https://{endpoint}/readyz"));
    if let Some(value) = authorization {
        request = request.header(AUTHORIZATION, value);
    }
    let response = match request.send() {
        Ok(response) => response,
        Err(error) if awaiting_api(&error) => return Ok(ApiReadiness::Pending),
        Err(error) => return Err(request_failed(&error)),
    };
    match response.status() {
        StatusCode::OK => {
            let mut body = Vec::new();
            response
                .take(17)
                .read_to_end(&mut body)
                .map_err(|_| invalid_reply())?;
            if body.len() <= 16 && body.trim_ascii() == b"ok" {
                Ok(ApiReadiness::Ready)
            } else {
                Err(invalid_reply())
            }
        }
        StatusCode::INTERNAL_SERVER_ERROR => Ok(ApiReadiness::Pending),
        StatusCode::FORBIDDEN => Ok(ApiReadiness::Forbidden),
        StatusCode::UNAUTHORIZED => Err(denied()),
        _ => Err(invalid_reply()),
    }
}

pub(crate) fn denied() -> Error {
    Error::new(
        ErrorCode::ApiDenied,
        "The verified Kubernetes API denied readiness for the selected principal.",
    )
}

/// Client for the inline principal, with the header that a bearer principal needs.
pub(crate) fn authorized_client(
    ca_data: &str,
    user: &Value,
    timeout: Duration,
) -> Result<(Client, Option<HeaderValue>), Error> {
    let principal = Principal::read(user)?;
    let mut client = trusted_client(ca_data, timeout)?;
    let mut authorization = None;
    match principal {
        Principal::Bearer(token) => authorization = Some(bearer(token)?),
        Principal::Certificate { chain, key } => {
            let mut pem = Zeroizing::new(STANDARD.decode(chain).map_err(|_| auth_unsupported())?);
            let key = Zeroizing::new(STANDARD.decode(key).map_err(|_| auth_unsupported())?);
            pem.push(b'\n');
            pem.extend_from_slice(&key);
            client = client.identity(Identity::from_pem(&pem).map_err(|_| auth_unsupported())?);
        }
    }
    Ok((client.build().map_err(|_| trust_failed())?, authorization))
}

/// Client whose only principal is the supplied bearer token.
pub(crate) fn bearer_client(
    ca_data: &str,
    token: &str,
    timeout: Duration,
) -> Result<(Client, HeaderValue), Error> {
    let client = trusted_client(ca_data, timeout)?
        .build()
        .map_err(|_| trust_failed())?;
    Ok((client, bearer(token)?))
}

fn trusted_client(
    ca_data: &str,
    timeout: Duration,
) -> Result<reqwest::blocking::ClientBuilder, Error> {
    let ca_pem = STANDARD.decode(ca_data).map_err(|_| trust_failed())?;
    let roots = Certificate::from_pem_bundle(&ca_pem)
        .ok()
        .filter(|roots| !roots.is_empty())
        .ok_or_else(trust_failed)?;
    Ok(Client::builder()
        .tls_certs_only(roots)
        .https_only(true)
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .tls_sslkeylogfile(false)
        .timeout(timeout))
}

fn bearer(token: &str) -> Result<HeaderValue, Error> {
    let value = Zeroizing::new(format!("Bearer {token}"));
    let mut header = HeaderValue::from_str(&value).map_err(|_| auth_unsupported())?;
    header.set_sensitive(true);
    Ok(header)
}

fn request_failed(error: &reqwest::Error) -> Error {
    if causes(error).any(<dyn StdError>::is::<rustls::Error>) {
        return trust_failed();
    }
    Error::new(
        ErrorCode::Provider,
        "Could not read readiness from the verified Kubernetes API.",
    )
}

/// Walk an error's causes, including those that nested I/O errors omit from `source`.
fn causes(error: &reqwest::Error) -> impl Iterator<Item = &(dyn StdError + 'static)> {
    iter::successors(error.source(), |&cause| {
        cause
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
            .map(|inner| inner as &(dyn StdError + 'static))
            .or_else(|| cause.source())
    })
}

/// Whether a request without a response shows an API that has not started serving yet.
///
/// Connection errors precede a verified TLS session. A rejected certificate has another kind.
#[implements("FR-068-AC-4")]
fn awaiting_api(error: &reqwest::Error) -> bool {
    error.is_timeout()
        || error.is_connect()
            && causes(error)
                .filter_map(|cause| cause.downcast_ref::<io::Error>())
                .any(|cause| not_serving(cause.kind()))
}

/// Whether a failed connection attempt can succeed once the endpoint is served.
pub(crate) fn not_serving(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::TimedOut
    )
}

fn trust_failed() -> Error {
    Error::new(
        ErrorCode::Target,
        "Could not verify TLS with the selected Kubernetes API.",
    )
}

fn auth_unsupported() -> Error {
    Error::new(
        ErrorCode::ApiAuthUnsupported,
        "The verified Kubernetes context needs an inline bearer token or client certificate and key.",
    )
}

fn invalid_reply() -> Error {
    Error::new(
        ErrorCode::Provider,
        "The verified Kubernetes API returned an invalid readiness response.",
    )
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    use ix_trace_rs::trace;
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use rustls::{ServerConfig, ServerConnection, StreamOwned};
    use serde_json::json;

    use super::*;
    use crate::{
        ApiClient, ApiConnection, ApiRequest, Cancellation, Executor as _, KubernetesApi as _,
        SystemExecutor,
    };

    const TIMEOUT: Duration = Duration::from_secs(5);
    const CA: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-ca.der");
    const CERT: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-server.der");
    const KEY: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-test-key.der");

    #[test]
    #[trace("FR-068-AC-4")]
    fn verified_https_distinguishes_startup_from_denial_and_refuses_redirects()
    -> Result<(), Box<dyn StdError>> {
        let listener = loopback()?;
        let endpoint = listener.local_addr()?;
        let config = server_config()?;
        let ca_data = ca_data(CA);
        let user = json!({"token":"fixture-selected"});
        let responses = [
            (
                "500 Internal Server Error",
                "",
                "healthz check failed",
                Ok(ApiReadiness::Pending),
            ),
            ("200 OK", "", "ok", Ok(ApiReadiness::Ready)),
            (
                "401 Unauthorized",
                "",
                "fixture-selected",
                Err(ErrorCode::ApiDenied),
            ),
            (
                "403 Forbidden",
                "",
                "fixture-selected",
                Ok(ApiReadiness::Forbidden),
            ),
            (
                "302 Found",
                "Location: /elsewhere\r\n",
                "",
                Err(ErrorCode::Provider),
            ),
            ("200 OK", "", "unexpected", Err(ErrorCode::Provider)),
        ];
        for (status, headers, body, expected) in responses {
            let received = thread::scope(|scope| {
                let server =
                    scope.spawn(|| respond(&listener, Arc::clone(&config), status, headers, body));
                let result = probe(endpoint, &ca_data, &user, TIMEOUT);
                assert!(
                    !matches!(&result, Err(error) if format!("{error:?}").contains("fixture-selected"))
                );
                assert_eq!(result.map_err(|error| error.code()), expected);
                server
                    .join()
                    .map_err(|_| io::Error::other("TLS fixture panicked"))?
            })?;
            assert!(received.starts_with("GET /readyz HTTP/1.1\r\n"));
            assert!(received.contains("\r\nauthorization: Bearer fixture-selected\r\n"));
            assert!(
                listener
                    .accept()
                    .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
            );
        }
        Ok(())
    }

    #[test]
    #[trace("FR-068-AC-4")]
    fn a_port_that_accepts_before_the_api_serves_stays_pending() -> Result<(), Box<dyn StdError>> {
        let listener = loopback()?;
        let endpoint = listener.local_addr()?;
        let ca_data = ca_data(CA);
        let user = json!({"token":"fixture-selected"});
        let executor = SystemExecutor::new(Cancellation::default());

        // A published port accepts and closes while nothing listens behind it.
        assert_eq!(
            executor.connect_api(endpoint, TIMEOUT)?,
            ApiConnection::Connected
        );
        drop(accept(&listener)?);
        thread::scope(|scope| {
            let proxy = scope.spawn(|| accept(&listener).map(drop));
            assert_eq!(
                probe(endpoint, &ca_data, &user, TIMEOUT)?,
                ApiReadiness::Pending
            );
            proxy
                .join()
                .map_err(|_| io::Error::other("proxy fixture panicked"))??;
            Ok::<_, Box<dyn StdError>>(())
        })?;

        // A port that accepts and never answers uses up only its own attempt.
        assert_eq!(
            probe(endpoint, &ca_data, &user, Duration::from_millis(100))?,
            ApiReadiness::Pending
        );
        drop(accept(&listener)?);

        let config = server_config()?;
        thread::scope(|scope| {
            let server = scope.spawn(|| respond(&listener, config, "200 OK", "", "ok"));
            assert_eq!(
                probe(endpoint, &ca_data, &user, TIMEOUT)?,
                ApiReadiness::Ready
            );
            server
                .join()
                .map_err(|_| io::Error::other("TLS fixture panicked"))??;
            Ok::<_, Box<dyn StdError>>(())
        })
    }

    #[test]
    #[trace("FR-068-AC-4")]
    fn untrusted_tls_and_unsupported_principals_cannot_report_pending()
    -> Result<(), Box<dyn StdError>> {
        let listener = loopback()?;
        let endpoint = listener.local_addr()?;
        let config = server_config()?;
        let wrong_ca = ca_data(CERT);
        thread::scope(|scope| {
            let server =
                scope.spawn(|| respond(&listener, config, "500 Internal Server Error", "", ""));
            let result = probe(
                endpoint,
                &wrong_ca,
                &json!({"token":"fixture-selected"}),
                TIMEOUT,
            );
            assert_eq!(
                result.err().map(|error| error.code()),
                Some(ErrorCode::Target)
            );
            assert!(matches!(server.join(), Ok(Err(_))));
        });
        for user in [
            json!({}),
            json!({"tokenFile":"unused"}),
            json!({"token":"fixture-selected","exec":{"command":"unneeded"}}),
            json!({"token":"fixture-selected","as":"other"}),
            json!({"token":"fixture-selected","client-key-data":"unused"}),
        ] {
            let result = probe(endpoint, &ca_data(CA), &user, TIMEOUT);
            assert_eq!(
                result.err().map(|error| error.code()),
                Some(ErrorCode::ApiAuthUnsupported)
            );
            assert!(
                listener
                    .accept()
                    .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
            );
        }
        Ok(())
    }

    #[test]
    #[trace("FR-102-AC-1", "FR-151-CON-1", "FR-152-AC-1")]
    fn bearer_and_operator_requests_use_only_their_own_headers() -> Result<(), Box<dyn StdError>> {
        let listener = loopback()?;
        let server = format!("https://{}", listener.local_addr()?);
        let config = server_config()?;
        let client = ApiClient::bearer(&server, &ca_data(CA), "fixture-candidate", TIMEOUT)?;
        for operator in [None, Some("fixture-operator")] {
            let request = thread::scope(|scope| {
                let fixture =
                    scope.spawn(|| respond(&listener, Arc::clone(&config), "200 OK", "", "{}"));
                let request = ApiRequest::get("/api/v1/namespaces");
                match operator {
                    Some(token) => client.send_as_operator(request, token),
                    None => client.send(request),
                }?;
                Ok::<_, Box<dyn StdError>>(
                    fixture
                        .join()
                        .map_err(|_| io::Error::other("TLS fixture panicked"))??,
                )
            })?;
            assert!(request.contains("\r\nauthorization: Bearer fixture-candidate\r\n"));
            assert_eq!(
                request.contains("\r\nx-ix-operator-authorization: Bearer fixture-operator\r\n"),
                operator.is_some()
            );
            assert!(
                !request
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .contains("fixture-")
            );
        }
        Ok(())
    }

    #[test]
    #[trace("FR-160-AC-1", "FR-109-AC-2")]
    fn api_requests_keep_their_path_principal_and_trust() -> Result<(), Box<dyn StdError>> {
        let listener = loopback()?;
        let server = format!("https://{}", listener.local_addr()?);
        let config = server_config()?;
        let user = json!({"token":"fixture-selected"});
        let client = ApiClient::new(&server, &ca_data(CA), &user, TIMEOUT)?;
        // A redirect is a reply for the caller and is never followed.
        for (status, code) in [("200 OK", 200), ("409 Conflict", 409), ("302 Found", 302)] {
            let (request, reply) = thread::scope(|scope| {
                let fixture = scope.spawn(|| {
                    respond(
                        &listener,
                        Arc::clone(&config),
                        status,
                        "Location: /other\r\n",
                        "{}",
                    )
                });
                let reply = client.send(ApiRequest::get("/api/v1/namespaces?limit=1"));
                fixture
                    .join()
                    .map_err(|_| io::Error::other("TLS fixture panicked"))?
                    .map(|request| (request, reply))
            })?;
            let mut reply = reply?;
            let mut body = String::new();
            reply.body.read_to_string(&mut body)?;
            assert_eq!((reply.status, body.as_str()), (code, "{}"));
            assert!(request.starts_with("GET /api/v1/namespaces?limit=1 HTTP/1.1\r\n"));
            assert!(request.contains("\r\nauthorization: Bearer fixture-selected\r\n"));
        }
        for path in ["api", "/api/../apis", ".invalid/api", "/api v1"] {
            let refused = client.send(ApiRequest::get(path)).err();
            assert_eq!(
                refused.map(|error| error.code()),
                Some(ErrorCode::Invalid),
                "{path}"
            );
        }
        Ok(())
    }

    fn loopback() -> io::Result<TcpListener> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        Ok(listener)
    }

    fn server_config() -> Result<Arc<ServerConfig>, rustls::Error> {
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(CERT)],
                PrivatePkcs8KeyDer::from(KEY).into(),
            )
            .map(Arc::new)
    }

    fn ca_data(der: &[u8]) -> String {
        STANDARD.encode(format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(der),
        ))
    }

    fn accept(listener: &TcpListener) -> io::Result<TcpStream> {
        let deadline = Instant::now() + TIMEOUT;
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
        // Darwin's accepted sockets inherit the listener's nonblocking mode.
        socket.set_nonblocking(false)?;
        Ok(socket)
    }

    fn respond(
        listener: &TcpListener,
        config: Arc<ServerConfig>,
        status: &str,
        headers: &str,
        body: &str,
    ) -> io::Result<String> {
        let socket = accept(listener)?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
        let server = ServerConnection::new(config).map_err(io::Error::other)?;
        let mut tls = StreamOwned::new(server, socket);
        let mut reader = BufReader::new(&mut tls);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            if reader.read_line(&mut request)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        write!(
            tls,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len(),
        )?;
        tls.flush()?;
        Ok(request)
    }
}
