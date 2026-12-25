// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Deployment diagnostics with sanitized operator-facing messages.

/// A stable local deployment failure classification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeployErrorCode {
    /// An input is malformed or incomplete.
    Invalid,
    /// Two selections, owners, or resources conflict.
    Conflict,
    /// A required capability or artifact is unavailable.
    Unavailable,
    /// A live provider state cannot authorize or confirm the next effect.
    Indeterminate,
    /// The invocation was interrupted.
    Interrupted,
    /// A provider failed before confirming the operation.
    Provider,
}

impl DeployErrorCode {
    /// Stable on-wire error code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "deploy_invalid",
            Self::Conflict => "deploy_conflict",
            Self::Unavailable => "deploy_unavailable",
            Self::Indeterminate => "deploy_indeterminate",
            Self::Interrupted => "deploy_interrupted",
            Self::Provider => "deploy_provider_failed",
        }
    }

    /// All published codes.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::Invalid,
            Self::Conflict,
            Self::Unavailable,
            Self::Indeterminate,
            Self::Interrupted,
            Self::Provider,
        ]
    }

    /// Parse a published code.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|kind| kind.as_str() == code)
    }

    pub(crate) const fn uncertain(self) -> bool {
        matches!(self, Self::Indeterminate | Self::Interrupted)
    }
}

/// Sanitized deployment diagnostic.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct DeployError {
    code: DeployErrorCode,
    message: Box<str>,
}

impl DeployError {
    /// Create a diagnostic without retaining raw provider payloads.
    #[must_use]
    pub fn new(code: DeployErrorCode, message: impl Into<Box<str>>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Return the stable diagnostic classification.
    #[must_use]
    pub const fn code(&self) -> DeployErrorCode {
        self.code
    }
}

pub(crate) fn invalid(message: impl Into<Box<str>>) -> DeployError {
    DeployError::new(DeployErrorCode::Invalid, message)
}

pub(crate) fn conflict(message: impl Into<Box<str>>) -> DeployError {
    DeployError::new(DeployErrorCode::Conflict, message)
}

pub(crate) fn unavailable(message: impl Into<Box<str>>) -> DeployError {
    DeployError::new(DeployErrorCode::Unavailable, message)
}
