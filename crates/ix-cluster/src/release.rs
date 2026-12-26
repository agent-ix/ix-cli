// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The shared state type of a local release (FR-210).

use std::fmt;

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

/// The observed state of one release.
///
/// A status read selects no intent and reads no revision, so it reports only `ready`, `unknown`
/// with `unreadable`, and the `degraded` reasons that a workload proves.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReleaseState {
    /// No revision of the release exists.
    Absent {},
    /// This process removed the release and observed that no revision remains.
    Halted {},
    /// All workloads are ready, and the release matches the selected intent, if there is one.
    Ready {},
    /// The release exists and needs work.
    Degraded {
        /// Observed cause.
        reason: ReleaseDegraded,
    },
    /// The state could not be proved.
    Unknown {
        /// Cause of the missing proof.
        reason: ReleaseUnknown,
    },
}

/// Why a release is degraded.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseDegraded {
    /// The last Helm command of the release failed.
    HelmFailed,
    /// The release does not have the selected inputs or managed credentials.
    IntentDiffers,
    /// A workload cannot finish its rollout without a change.
    WorkloadFailed,
    /// A workload has not finished its rollout.
    WorkloadPending,
    /// Every workload wants zero replicas.
    ScaledToZero,
}

/// Why the state of a release is not known.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseUnknown {
    /// An observation that decides the state failed.
    Unreadable,
    /// The last revision belongs to another chart.
    ForeignOwner,
    /// A command changed the last revision and did not finish.
    OperationPending,
}

impl ReleaseDegraded {
    /// The published spelling of this reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HelmFailed => "helm_failed",
            Self::IntentDiffers => "intent_differs",
            Self::WorkloadFailed => "workload_failed",
            Self::WorkloadPending => "workload_pending",
            Self::ScaledToZero => "scaled_to_zero",
        }
    }
}

impl ReleaseUnknown {
    /// The published spelling of this reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unreadable => "unreadable",
            Self::ForeignOwner => "foreign_owner",
            Self::OperationPending => "operation_pending",
        }
    }
}

impl ReleaseState {
    /// The state of a release whose workloads have these states, or `None` without a workload.
    ///
    /// The worst workload decides. Only a release without a wanted replica is at zero.
    #[must_use]
    #[implements("FR-210-AC-1", "FR-210-AC-6")]
    pub fn of_workloads(workloads: impl IntoIterator<Item = Self>) -> Option<Self> {
        workloads.into_iter().max_by_key(|state| match state {
            Self::Degraded {
                reason:
                    ReleaseDegraded::HelmFailed
                    | ReleaseDegraded::IntentDiffers
                    | ReleaseDegraded::WorkloadFailed,
            } => 4,
            Self::Unknown { .. } => 3,
            Self::Degraded {
                reason: ReleaseDegraded::WorkloadPending,
            } => 2,
            Self::Ready {} => 1,
            Self::Absent {}
            | Self::Halted {}
            | Self::Degraded {
                reason: ReleaseDegraded::ScaledToZero,
            } => 0,
        })
    }
}

impl fmt::Display for ReleaseState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent {} => formatter.write_str("absent"),
            Self::Halted {} => formatter.write_str("halted"),
            Self::Ready {} => formatter.write_str("ready"),
            Self::Degraded { reason } => write!(formatter, "degraded ({})", reason.as_str()),
            Self::Unknown { reason } => write!(formatter, "unknown ({})", reason.as_str()),
        }
    }
}
