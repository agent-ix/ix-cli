// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The shared state type of a local release (FR-210).

use serde::{Deserialize, Serialize};

/// The state that a status read proves for one app.
///
/// A status read selects no intent and reads no revision, so the states and reasons that need
/// one have no value here.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReleaseState {
    /// All workloads are ready.
    Ready {},
    /// The app exists and one of its workloads is not ready.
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
}
