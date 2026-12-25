// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Service discovery and the OAuth 2.0 Device Authorization Grant (RFC 8628).

use std::time::Duration;

use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::Deserialize;
use serde_json::json;
use url::Url;
use zeroize::Zeroizing;

use crate::error::{AuthError, Status};
use crate::host::Endpoint;
use crate::transport::{Clock, Reply, Transport, Unanswered};

const DISCOVERY_PATH: &str = "/.well-known/agentix-service.json";
const CLIENT_ID: &str = "ix-cli";
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const DEFAULT_INTERVAL: u64 = 5;
const SLOW_DOWN: Duration = Duration::from_secs(5);
const LONGEST_LIFETIME: Duration = Duration::from_secs(3600);

/// The published service document. A newer service may add members.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Document {
    schema_version: String,
    service: Identity,
    issuer: String,
    audience: String,
    scopes_supported: Option<Vec<String>>,
    device_authorization_endpoint: String,
    device_token_endpoint: String,
    device_request_endpoint: String,
    approval_uri: String,
    token_refresh_endpoint: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Identity {
    name: String,
}

/// Admitted login settings of one service.
#[derive(Debug)]
pub(crate) struct Service {
    pub(crate) audience: String,
    pub(crate) scope: String,
    authorization: Url,
    token: Url,
    approval: Url,
}

impl Service {
    /// Reads and admits the service document before any login request.
    #[implements("FR-171-AC-1", "FR-171-AC-4")]
    pub(crate) fn discover(
        endpoint: &Endpoint,
        transport: &impl Transport,
    ) -> Result<Self, AuthError> {
        let failed = |status| AuthError::DiscoveryFailed(Status(status));
        let reply = transport
            .get(&endpoint.address(DISCOVERY_PATH))
            .map_err(|Unanswered| failed(None))?;
        if !reply.is_success() {
            return Err(failed(Some(reply.status)));
        }
        let document: Document = serde_json::from_slice(&reply.body)
            .map_err(|_| AuthError::DiscoveryInvalid("document"))?;
        for (name, value) in [
            ("schema_version", &document.schema_version),
            ("service.name", &document.service.name),
            ("issuer", &document.issuer),
            ("audience", &document.audience),
            ("device_request_endpoint", &document.device_request_endpoint),
            ("token_refresh_endpoint", &document.token_refresh_endpoint),
        ] {
            if value.trim().is_empty() || value.contains(char::is_control) {
                return Err(AuthError::DiscoveryInvalid(name));
            }
        }
        let own = |name, address: &str| {
            endpoint
                .own(address)
                .ok_or(AuthError::DiscoveryInvalid(name))
        };
        Ok(Self {
            scope: document
                .scopes_supported
                .ok_or(AuthError::DiscoveryInvalid("scopes_supported"))?
                .join(" "),
            authorization: own(
                "device_authorization_endpoint",
                &document.device_authorization_endpoint,
            )?,
            token: own("device_token_endpoint", &document.device_token_endpoint)?,
            approval: endpoint
                .page(&document.approval_uri)
                .ok_or(AuthError::DiscoveryInvalid("approval_uri"))?,
            audience: document.audience,
        })
    }

    /// Requests a device code for the operator to approve.
    #[implements("FR-171-AC-1")]
    pub(crate) fn authorize(
        &self,
        transport: &impl Transport,
        clock: &impl Clock,
    ) -> Result<Authorization, AuthError> {
        #[derive(Deserialize)]
        struct Granted {
            device_code: String,
            user_code: String,
            expires_in: Option<u64>,
            interval: Option<u64>,
        }

        let request = json!({
            "client_id": CLIENT_ID, "audience": self.audience, "scope": self.scope,
        });
        let failed = |status| AuthError::AuthorizeFailed(Status(status));
        let reply = transport
            .post(&self.authorization, &request.to_string())
            .map_err(|Unanswered| failed(None))?;
        if !reply.is_success() {
            return Err(failed(Some(reply.status)));
        }
        let granted: Granted =
            serde_json::from_slice(&reply.body).map_err(|_| failed(Some(reply.status)))?;
        let shown = |character: char| character.is_ascii_graphic() || character == ' ';
        if granted.device_code.is_empty()
            || granted.user_code.trim().is_empty()
            || !granted.user_code.chars().all(shown)
        {
            return Err(failed(Some(reply.status)));
        }
        let mut page = self.approval.clone();
        page.query_pairs_mut()
            .append_pair("user_code", &granted.user_code);
        let lifetime = granted
            .expires_in
            .map_or(LONGEST_LIFETIME, Duration::from_secs)
            .min(LONGEST_LIFETIME);
        Ok(Authorization {
            device_code: SecretValue::new(granted.device_code),
            approval: Approval {
                code: granted.user_code,
                page,
            },
            interval: Duration::from_secs(granted.interval.unwrap_or(DEFAULT_INTERVAL).max(1)),
            deadline: clock.elapsed().saturating_add(lifetime),
        })
    }

    /// Waits for the operator's decision.
    #[implements("FR-171-AC-2", "FR-171-AC-5")]
    pub(crate) fn poll(
        &self,
        authorization: &Authorization,
        transport: &impl Transport,
        clock: &impl Clock,
    ) -> Result<Tokens, AuthError> {
        let request = Zeroizing::new(
            json!({
                "grant_type": DEVICE_CODE_GRANT,
                "device_code": authorization.device_code.expose_secret(),
                "client_id": CLIENT_ID,
            })
            .to_string(),
        );
        let mut interval = authorization.interval;
        loop {
            let remaining = authorization.deadline.saturating_sub(clock.elapsed());
            clock.sleep(interval.min(remaining));
            if clock.elapsed() >= authorization.deadline {
                return Err(AuthError::ExpiredToken);
            }
            let reply = transport
                .post(&self.token, &request)
                .map_err(|Unanswered| AuthError::TokenFailed(Status(None)))?;
            match decide(&reply)? {
                Decision::Approved(tokens) => return Ok(tokens),
                Decision::Pending => {}
                Decision::SlowDown => interval = interval.saturating_add(SLOW_DOWN),
            }
        }
    }
}

/// A device code that waits for approval.
pub(crate) struct Authorization {
    device_code: SecretValue,
    pub(crate) approval: Approval,
    interval: Duration,
    deadline: Duration,
}

/// What the operator needs to approve the login.
pub(crate) struct Approval {
    pub(crate) code: String,
    pub(crate) page: Url,
}

/// Tokens of an approved login.
pub(crate) struct Tokens {
    pub(crate) access: SecretValue,
    pub(crate) refresh: Option<SecretValue>,
    /// Lifetime that the service stated.
    pub(crate) lifetime: Option<Duration>,
    pub(crate) scope: Option<String>,
}

enum Decision {
    Approved(Tokens),
    Pending,
    SlowDown,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TokenReply {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    scope: Option<String>,
    error: Option<String>,
}

fn decide(reply: &Reply) -> Result<Decision, AuthError> {
    // An intermediary can answer without a JSON body.
    let answer: TokenReply = serde_json::from_slice(&reply.body).unwrap_or_default();
    if reply.is_success() && !answer.access_token.is_empty() {
        return Ok(Decision::Approved(Tokens {
            access: SecretValue::new(answer.access_token),
            refresh: answer
                .refresh_token
                .filter(|token| !token.is_empty())
                .map(SecretValue::new),
            lifetime: answer.expires_in.map(Duration::from_secs),
            scope: answer.scope,
        }));
    }
    match answer.error.as_deref() {
        Some("authorization_pending") => Ok(Decision::Pending),
        Some("slow_down") => Ok(Decision::SlowDown),
        Some("access_denied") => Err(AuthError::AccessDenied),
        Some("expired_token") => Err(AuthError::ExpiredToken),
        _ if reply.status == 428 => Ok(Decision::Pending),
        _ => Err(AuthError::TokenFailed(Status(Some(reply.status)))),
    }
}
