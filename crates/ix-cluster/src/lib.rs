// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Target-bound kind lifecycle and provider coordination (FR-065 through FR-071).

#![forbid(unsafe_code)]

mod api;
mod bootstrap;
mod bootstrap_admission;
mod bootstrap_images;
mod certificates;
mod cluster;
mod health;
mod inventory;
mod ports;
mod process;
mod readiness;

pub use api::{ApiClient, ApiMethod, ApiReply, ApiRequest, KubernetesApi};
pub use bootstrap::{
    BootstrapCapabilities, BootstrapConfig, BootstrapRequest, BootstrapServices, CatalogEntry,
    CredentialBroker, InitProgress, InitReport, ManifestSource, Mount, Phase, PhaseResult,
};
pub use certificates::{CertificateReport, RefreshMode};
pub use cluster::{
    Cluster, ClusterIdentity, Context, DeploymentContext, DeploymentGuard, DownReport, Environment,
    MemberOutcome, MemberReport, Power, PowerFailure, PowerReport, PromptReply, Question, Target,
    TunnelHook,
};
pub use health::{Health, NodeHealth, PodHealth};
pub use inventory::{
    Address, App, AppHealth, ClusterReport, ClusterState, Image, LocalReport, Observed,
    REPORT_SCHEMA_VERSION, UnreadableReason, Volume,
};
pub use ports::HostPorts;
pub use process::{
    ApiConnection, ApiReadiness, Cancellation, CommandRequest, CommandResult, Executor, Program,
    ProtectedCommandResult, SystemExecutor,
};

/// Stable cluster lifecycle failure categories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    /// Invalid selection or input.
    Invalid,
    /// The named cluster is absent.
    Absent,
    /// Provider evidence could not be obtained.
    Provider,
    /// Provider evidence cannot authorize the effect.
    Target,
    /// The verified API refused the selected principal.
    ApiDenied,
    /// The selected kubeconfig authentication cannot be used safely.
    ApiAuthUnsupported,
    /// A conflicting local invocation owns the cluster.
    Busy,
    /// The invocation was interrupted.
    Interrupted,
    /// The observation did not arrive within its deadline.
    Timeout,
    /// Deletion confirmation did not match.
    Mismatch,
    /// A configured capability could not be invoked safely.
    Unavailable,
    /// A required phase or external write failed.
    Failed,
}

/// A redacted lifecycle diagnostic.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    code: ErrorCode,
    message: String,
}

impl Error {
    /// Create an error from a stable code and a message safe for operator output.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// The stable classification for this diagnostic.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        self.code
    }

    fn interrupted() -> Self {
        Self::new(
            ErrorCode::Interrupted,
            "Cluster operation interrupted. Any in-flight effect may have completed.",
        )
    }
}
