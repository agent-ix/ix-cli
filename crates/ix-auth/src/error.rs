// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Login failures without tokens, codes or service text.

use std::fmt;
use std::io;

use ix_config::{ConfigError, ErrorCode};
use ix_secrets::{SecretsError, SecretsErrorCode};

/// HTTP status of a refused request, when the service answered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Status(pub(crate) Option<u16>);

impl fmt::Display for Status {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(status) => write!(formatter, "HTTP {status}"),
            None => formatter.write_str("no usable response"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AuthError {
    #[error("The command arguments are invalid.")]
    Arguments,
    #[error("The host must be a name or address with an optional port.")]
    HostInvalid,
    #[error("Plain HTTP is allowed only for dev.ix hosts.")]
    HostInsecure,
    #[error("The stored session under this host's key belongs to another host.")]
    HostConflict,
    #[error("Could not read the service's login settings ({0}).")]
    DiscoveryFailed(Status),
    #[error("The service's login settings have an unusable `{0}`.")]
    DiscoveryInvalid(&'static str),
    #[error("The service refused to start a login ({0}).")]
    AuthorizeFailed(Status),
    #[error("The login was denied.")]
    AccessDenied,
    #[error("The login code expired before approval.")]
    ExpiredToken,
    #[error("The service did not return a token ({0}).")]
    TokenFailed(Status),
    #[error("Another command changed the login session during the logout.")]
    SessionChanged,
    #[error("Could not lock the login session.")]
    LockFailed(#[source] io::Error),
    #[error("{message}")]
    Configuration { code: &'static str, message: String },
    #[error(transparent)]
    Secrets(#[from] SecretsError),
    #[error("Could not write the result.")]
    Output(#[from] io::Error),
}

impl From<&ConfigError> for AuthError {
    fn from(error: &ConfigError) -> Self {
        Self::Configuration {
            code: error.code().diagnostic_kind(),
            message: error.to_string(),
        }
    }
}

impl From<ConfigError> for AuthError {
    fn from(error: ConfigError) -> Self {
        Self::from(&error)
    }
}

impl AuthError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Arguments => "invalid_invocation",
            Self::HostInvalid => "host_invalid",
            Self::HostInsecure => "host_insecure",
            Self::HostConflict => "host_conflict",
            Self::DiscoveryFailed(_) => "discovery_failed",
            Self::DiscoveryInvalid(_) => "discovery_invalid",
            Self::AuthorizeFailed(_) => "authorize_failed",
            Self::AccessDenied => "access_denied",
            Self::ExpiredToken => "expired_token",
            Self::TokenFailed(_) => "token_failed",
            Self::SessionChanged => ErrorCode::EditConflict.diagnostic_kind(),
            Self::LockFailed(_) => "session_lock_failed",
            Self::Configuration { code, .. } => code,
            Self::Secrets(error) => error.code().as_str(),
            Self::Output(_) => "output_failed",
        }
    }

    pub(crate) fn remedy(&self) -> Option<&'static str> {
        match self {
            Self::Arguments => Some("Run the command with `--help` for usage."),
            Self::HostInsecure => Some("Use HTTPS, or pass --insecure for a trusted network."),
            Self::HostConflict => Some("Run `ix whoami` and log out of the other host first."),
            Self::ExpiredToken => Some("Run the login again."),
            Self::SessionChanged => Some("Run `ix whoami`, then log out again if needed."),
            Self::Configuration { .. } => Some("Run `ix config doctor`."),
            Self::Secrets(error) if error.code() == SecretsErrorCode::SharedAgeReadOnly => Some(
                "Run `ix config takeover`, set IX_AGE_STORE=isolated or use the operating-system keyring.",
            ),
            _ => None,
        }
    }
}
