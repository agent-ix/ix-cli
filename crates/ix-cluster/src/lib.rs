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
mod events;
mod inventory;
mod ports;
mod process;
mod readiness;
mod redact;
mod release;
mod selector;
mod status;
mod tools;
pub mod workload;

pub use api::{ApiClient, ApiMethod, ApiReply, ApiRequest, KubernetesApi};
pub use bootstrap::{
    BootstrapCapabilities, BootstrapConfig, BootstrapRequest, BootstrapServices, CatalogEntry,
    CredentialBroker, InitProgress, InitReport, ManifestSource, Mount, Phase, PhaseResult,
};
pub use certificates::{CertificateReport, RefreshMode};
pub use cluster::{
    Cluster, ClusterIdentity, Context, CreateOutcome, DeploymentContext, DeploymentGuard,
    DownReport, Environment, MemberOutcome, MemberReport, Power, PowerFailure, PowerReport,
    PromptReply, Question, Target, TunnelHook,
};
pub use events::{ClusterCompletion, ClusterEvent, PowerCompletion, PowerState};
pub use inventory::{Address, App, Image, LocalReport, REPORT_SCHEMA_VERSION, Volume};
pub use ports::HostPorts;
pub use process::{
    ApiConnection, ApiReadiness, Cancellation, CommandRequest, CommandResult, Executor, Program,
    ProtectedCommandResult, SystemExecutor,
};
pub use redact::Redactor;
pub use release::{ReleaseDegraded, ReleaseState, ReleaseUnknown};
pub use selector::LabelSelector;
pub use status::{
    ClusterReason, ClusterState, ClusterStatus, Holder, NodeStatus, NotReadReason, NotStatedReason,
    Observed, PodPhase, PodReason, UnhealthyPod, UnreadableReason,
};
pub use tools::{SuppliedTool, supplied_tool};

use serde::{Deserialize, Serialize};

/// Stable cluster lifecycle failure categories.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "&'static str")]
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

impl ErrorCode {
    const ALL: [Self; 12] = [
        Self::Invalid,
        Self::Absent,
        Self::Provider,
        Self::Target,
        Self::ApiDenied,
        Self::ApiAuthUnsupported,
        Self::Busy,
        Self::Interrupted,
        Self::Timeout,
        Self::Mismatch,
        Self::Unavailable,
        Self::Failed,
    ];

    /// The published spelling of this code in diagnostics and reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "cluster_invalid",
            Self::Absent => "cluster_absent",
            Self::Provider => "cluster_provider_failed",
            Self::Target => "cluster_target_unverified",
            Self::ApiDenied => "cluster_api_denied",
            Self::ApiAuthUnsupported => "cluster_api_auth_unsupported",
            Self::Busy => "cluster_busy",
            Self::Interrupted => "cluster_interrupted",
            Self::Timeout => "cluster_timeout",
            Self::Mismatch => "cluster_name_mismatch",
            Self::Unavailable => "cluster_unavailable",
            Self::Failed => "cluster_failed",
        }
    }
}

impl From<ErrorCode> for &'static str {
    fn from(code: ErrorCode) -> Self {
        code.as_str()
    }
}

impl TryFrom<String> for ErrorCode {
    type Error = UnknownErrorCode;

    fn try_from(text: String) -> Result<Self, UnknownErrorCode> {
        Self::ALL
            .into_iter()
            .find(|code| code.as_str() == text)
            .ok_or(UnknownErrorCode)
    }
}

/// A report names a code that this version does not define.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("unknown cluster error code")]
pub struct UnknownErrorCode;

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
