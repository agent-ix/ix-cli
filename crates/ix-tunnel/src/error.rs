// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable tunnel failures with secret-free messages.

use std::borrow::Cow;

use ix_config::ConfigError;

/// Programmatic reason for a refused or failed tunnel operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    /// A hostname, selection or setting is malformed.
    Invalid,
    /// The selected release or exposure does not exist.
    Absent,
    /// A required credential is missing.
    Credential,
    /// No verified chart or routing profile admits the operation.
    Unadmitted,
    /// Existing state belongs to another owner or is ambiguous.
    Conflict,
    /// An earlier change is recorded and its outcome still needs an explicit decision.
    Pending,
    /// The provider refused the request or could not be reached.
    Provider,
    /// The provider answered with malformed evidence.
    Protocol,
    /// Durable state could not be read or written.
    State,
    /// The connector rollout failed.
    Failed,
    /// The provider outcome could not be determined.
    Unresolved,
    /// The invocation was interrupted.
    Interrupted,
}

impl ErrorCode {
    /// Stable diagnostic spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "tunnel_invalid",
            Self::Absent => "tunnel_absent",
            Self::Credential => "tunnel_credential_missing",
            Self::Unadmitted => "tunnel_unadmitted",
            Self::Conflict => "tunnel_conflict",
            Self::Pending => "tunnel_pending",
            Self::Provider => "tunnel_provider_failed",
            Self::Protocol => "tunnel_provider_invalid",
            Self::State => "tunnel_state_failed",
            Self::Failed => "tunnel_failed",
            Self::Unresolved => "tunnel_unresolved",
            Self::Interrupted => "tunnel_interrupted",
        }
    }
}

/// A redacted tunnel diagnostic.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    code: ErrorCode,
    message: Cow<'static, str>,
}

impl Error {
    /// Create a diagnostic from a stable code and text that holds no credential.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Stable classification of this failure.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        self.code
    }

    pub(crate) fn invalid(message: &'static str) -> Self {
        Self::new(ErrorCode::Invalid, message)
    }

    pub(crate) fn conflict(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }

    pub(crate) fn protocol(message: &'static str) -> Self {
        Self::new(ErrorCode::Protocol, message)
    }
}

impl From<ConfigError> for Error {
    fn from(error: ConfigError) -> Self {
        // Configuration errors name a path or a field and never a value.
        Self::new(ErrorCode::State, error.to_string())
    }
}

impl From<ix_cluster::Error> for Error {
    fn from(error: ix_cluster::Error) -> Self {
        use ix_cluster::ErrorCode as Cluster;

        let code = match error.code() {
            Cluster::Interrupted => ErrorCode::Interrupted,
            Cluster::Timeout => ErrorCode::Unresolved,
            Cluster::Absent => ErrorCode::Absent,
            _ => ErrorCode::Provider,
        };
        Self::new(code, error.to_string())
    }
}
