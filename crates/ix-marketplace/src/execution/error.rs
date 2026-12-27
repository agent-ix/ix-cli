// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::io;

use ix_module::protocol::{BrokerFailure, ProtocolError, ProtocolErrorCode, ProtocolPhase};

/// Stable classification of a module execution failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionErrorCode {
    /// The authority refused the launch, or the root is ineligible.
    Denied(BrokerFailure),
    /// The catalog withdrew the installed release or one of its dependencies.
    Withdrawn,
    /// The structured exchange failed.
    Protocol(ProtocolErrorCode),
    /// The arguments cannot be sent in one protocol frame.
    InvocationTooLarge,
    /// The executable did not start.
    Spawn,
    /// The host lost supervision of a started child.
    Wait,
    /// A module claimed a built-in or already registered root.
    RootConflict,
    /// A registration named a root that the module does not declare.
    RootUndeclared,
}

/// A failure to register, launch or supervise a module route.
#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    /// The authority refused the launch, or the root is ineligible.
    #[error("The module is not authorized to run: {}.", denial_text(*.0))]
    Denied(BrokerFailure),
    /// The catalog withdrew the installed release or one of its dependencies.
    #[error("{0}")]
    Withdrawn(String),
    /// The structured exchange failed and its report was withheld.
    #[error("The module exchange failed during {}: {source}.", phase_text(*.phase))]
    Protocol {
        /// Typed protocol failure.
        source: ProtocolError,
        /// Exchange stage at the time of the failure.
        phase: ProtocolPhase,
    },
    /// The arguments cannot be sent in one protocol frame.
    #[error("The arguments exceed the structured invocation limit.")]
    InvocationTooLarge,
    /// The executable did not start.
    #[error("Could not start the module executable.")]
    Spawn(#[source] io::Error),
    /// The host lost supervision of a started child.
    #[error("Could not supervise the module executable.")]
    Wait(#[source] io::Error),
    /// A module claimed a built-in or already registered root.
    #[error("Command root `{0}` already has an owner.")]
    RootConflict(String),
    /// A registration named a root that the module does not declare.
    #[error("The module does not declare command root `{0}`.")]
    RootUndeclared(String),
}

impl ExecutionError {
    /// Return the failure's stable classification.
    #[must_use]
    pub fn code(&self) -> ExecutionErrorCode {
        match self {
            Self::Denied(reason) => ExecutionErrorCode::Denied(*reason),
            Self::Withdrawn(_) => ExecutionErrorCode::Withdrawn,
            Self::Protocol { source, .. } => ExecutionErrorCode::Protocol(source.code()),
            Self::InvocationTooLarge => ExecutionErrorCode::InvocationTooLarge,
            Self::Spawn(_) => ExecutionErrorCode::Spawn,
            Self::Wait(_) => ExecutionErrorCode::Wait,
            Self::RootConflict(_) => ExecutionErrorCode::RootConflict,
            Self::RootUndeclared(_) => ExecutionErrorCode::RootUndeclared,
        }
    }
}

/// Return the contract's wire spelling of a denial for diagnostics.
#[must_use]
pub const fn denial_reason(reason: BrokerFailure) -> &'static str {
    match reason {
        BrokerFailure::CapabilityDenied => "capability_denied",
        BrokerFailure::TrustDenied => "trust_denied",
        BrokerFailure::ModuleInactive => "module_inactive",
        BrokerFailure::ActivationStale => "activation_stale",
        BrokerFailure::ArtifactMismatch => "artifact_mismatch",
        BrokerFailure::PublicationUncertain => "publication_uncertain",
        BrokerFailure::StateInvalid => "state_invalid",
        BrokerFailure::StorageUnavailable => "storage_unavailable",
        BrokerFailure::InvalidParameters => "invalid_parameters",
        BrokerFailure::ProviderUnavailable => "provider_unavailable",
        BrokerFailure::OperationFailed => "operation_failed",
    }
}

const fn denial_text(reason: BrokerFailure) -> &'static str {
    match reason {
        BrokerFailure::CapabilityDenied => "no current grant or requirement permits this command",
        BrokerFailure::TrustDenied => "its artifact is not trusted",
        BrokerFailure::ModuleInactive => "it has no active binding",
        BrokerFailure::ActivationStale => "its activation has changed",
        BrokerFailure::ArtifactMismatch => "its executable is outside the verified artifact",
        BrokerFailure::PublicationUncertain => "a pending publication needs recovery",
        BrokerFailure::StateInvalid => "its authority records are invalid",
        BrokerFailure::StorageUnavailable => "its authority records cannot be read",
        BrokerFailure::InvalidParameters => "the request parameters are invalid",
        BrokerFailure::ProviderUnavailable => "a required provider is unavailable",
        BrokerFailure::OperationFailed => "an authorized operation failed",
    }
}

const fn phase_text(phase: ProtocolPhase) -> &'static str {
    match phase {
        ProtocolPhase::Negotiation => "negotiation",
        ProtocolPhase::Running => "execution",
        ProtocolPhase::Completion | ProtocolPhase::Complete => "completion",
    }
}
