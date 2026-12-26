// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Kubernetes API requests under the verified invocation context (FR-109, FR-160).

use std::io::Read;
use std::time::{Duration, Instant};

use ix_trace_rs::implements;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use zeroize::Zeroizing;

use crate::readiness::{authorized_client, bearer_client};
use crate::{Context, Error, ErrorCode};

/// Longest time for one request, including its complete reply.
const REQUEST_LIMIT: Duration = Duration::from_secs(60);

/// HTTP verb of one Kubernetes API request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApiMethod {
    /// Read an object, list or stream.
    Get,
    /// Create an object at an unoccupied name.
    Post,
    /// Replace an object.
    Put,
    /// Change some fields of an object.
    Patch,
    /// Delete an object.
    Delete,
}

/// One request below the verified server URL.
#[derive(Clone, Copy)]
pub struct ApiRequest<'a> {
    /// Request verb.
    pub method: ApiMethod,
    /// Absolute path with an optional query, already percent-encoded.
    pub path: &'a str,
    /// Accepted reply format, JSON when absent.
    pub accept: Option<&'a str>,
    /// Payload format of `body`, JSON when absent.
    pub content_type: Option<&'a str>,
    /// Payload, which may contain protected material.
    pub body: &'a [u8],
}

impl<'a> ApiRequest<'a> {
    /// Read one path as JSON.
    #[must_use]
    pub const fn get(path: &'a str) -> Self {
        Self {
            method: ApiMethod::Get,
            path,
            accept: None,
            content_type: None,
            body: &[],
        }
    }
}

/// Status and unread body of one reply. The body may contain protected material.
pub struct ApiReply {
    /// HTTP status code.
    pub status: u16,
    /// Declared reply format.
    pub content_type: Option<String>,
    /// Reply payload, which for a watch arrives over time.
    pub body: Box<dyn Read + Send>,
}

/// Kubernetes API of one verified cluster.
pub trait KubernetesApi: Sync {
    /// Send one request without a retry or a redirect.
    ///
    /// # Errors
    /// Returns a typed transport failure. A refusal by the server is a reply.
    fn send(&self, request: ApiRequest<'_>) -> Result<ApiReply, Error>;

    /// Send one request and bound transport time by the caller's deadline.
    ///
    /// The default is for fixtures whose replies do not block on transport I/O.
    ///
    /// # Errors
    /// Returns a typed timeout if the deadline has elapsed, or the failure of `send`.
    fn send_until(&self, request: ApiRequest<'_>, deadline: Instant) -> Result<ApiReply, Error> {
        remaining(deadline)?;
        self.send(request)
    }

    /// Send one request that also carries an operator token for the service behind the
    /// Service proxy. The API server consumes `Authorization`, so the token travels in
    /// `X-Ix-Operator-Authorization`.
    ///
    /// # Errors
    /// Refuses a transport that cannot carry the header, and returns the failures of `send`.
    fn send_as_operator(&self, request: ApiRequest<'_>, token: &str) -> Result<ApiReply, Error> {
        let _ = (request, token);
        Err(Error::new(
            ErrorCode::Unavailable,
            "This Kubernetes transport cannot carry an operator token.",
        ))
    }
}

/// Client that is bound to the endpoint, trust and principal of one context.
pub struct ApiClient {
    client: Client,
    server: String,
    authorization: Option<HeaderValue>,
}

impl Context {
    /// Open the API of this verified context for scoped requests.
    ///
    /// # Errors
    /// Refuses a principal or trust anchor that the kubeconfig does not hold inline.
    pub fn api(&self) -> Result<ApiClient, Error> {
        ApiClient::new(self.server(), self.ca_data(), &self.user, REQUEST_LIMIT)
    }

    /// Open the same verified API with only the supplied bearer token as its principal.
    ///
    /// # Errors
    /// Refuses a token or trust anchor that cannot be used.
    pub fn bearer_api(&self, token: &str) -> Result<ApiClient, Error> {
        ApiClient::bearer(self.server(), self.ca_data(), token, REQUEST_LIMIT)
    }
}

impl ApiClient {
    pub(crate) fn new(
        server: &str,
        ca_data: &str,
        user: &serde_json::Value,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let (client, authorization) = authorized_client(ca_data, user, timeout)?;
        Ok(Self {
            client,
            server: server.trim_end_matches('/').to_owned(),
            authorization,
        })
    }

    pub(crate) fn bearer(
        server: &str,
        ca_data: &str,
        token: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let (client, authorization) = bearer_client(ca_data, token, timeout)?;
        Ok(Self {
            client,
            server: server.trim_end_matches('/').to_owned(),
            authorization: Some(authorization),
        })
    }
}

impl KubernetesApi for ApiClient {
    #[implements("FR-160-AC-1")]
    fn send(&self, request: ApiRequest<'_>) -> Result<ApiReply, Error> {
        self.dispatch(request, None, None)
    }

    fn send_until(&self, request: ApiRequest<'_>, deadline: Instant) -> Result<ApiReply, Error> {
        self.dispatch(request, None, Some(deadline))
    }

    #[implements("FR-152-AC-1")]
    fn send_as_operator(&self, request: ApiRequest<'_>, token: &str) -> Result<ApiReply, Error> {
        let value = Zeroizing::new(format!("Bearer {token}"));
        let mut header = HeaderValue::from_str(&value).map_err(|_| {
            Error::new(
                ErrorCode::Invalid,
                "The operator token has an invalid form.",
            )
        })?;
        header.set_sensitive(true);
        self.dispatch(request, Some(header), None)
    }
}

impl ApiClient {
    fn dispatch(
        &self,
        request: ApiRequest<'_>,
        operator: Option<HeaderValue>,
        deadline: Option<Instant>,
    ) -> Result<ApiReply, Error> {
        let failed = || {
            Error::new(
                ErrorCode::Provider,
                "The verified Kubernetes API did not answer the request.",
            )
        };
        let url = format!("{}{}", self.server, request.path);
        // A parser can rewrite dot segments, which would leave the admitted path.
        if !request.path.starts_with('/')
            || reqwest::Url::parse(&url).map_err(|_| failed())?.as_str() != url
        {
            return Err(Error::new(
                ErrorCode::Invalid,
                "The Kubernetes API path is not in its canonical form.",
            ));
        }
        let mut call = match request.method {
            ApiMethod::Get => self.client.get(url),
            ApiMethod::Post => self.client.post(url),
            ApiMethod::Put => self.client.put(url),
            ApiMethod::Patch => self.client.patch(url),
            ApiMethod::Delete => self.client.delete(url),
        }
        .header(ACCEPT, request.accept.unwrap_or("application/json"));
        if let Some(value) = &self.authorization {
            call = call.header(AUTHORIZATION, value.clone());
        }
        if let Some(value) = operator {
            call = call.header("X-Ix-Operator-Authorization", value);
        }
        if !request.body.is_empty() {
            call = call
                .header(
                    CONTENT_TYPE,
                    request.content_type.unwrap_or("application/json"),
                )
                .body(request.body.to_vec());
        }
        if let Some(deadline) = deadline {
            call = call.timeout(remaining(deadline)?);
        }
        let reply = call.send().map_err(|error| {
            if deadline.is_some() && error.is_timeout() {
                deadline_elapsed()
            } else {
                failed()
            }
        })?;
        Ok(ApiReply {
            status: reply.status().as_u16(),
            content_type: reply
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            body: Box::new(reply),
        })
    }
}

fn remaining(deadline: Instant) -> Result<Duration, Error> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(deadline_elapsed)
}

fn deadline_elapsed() -> Error {
    Error::new(
        ErrorCode::Timeout,
        "The Kubernetes request deadline elapsed.",
    )
}
