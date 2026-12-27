// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! State and final reports emitted by a guarded deployment.

use ix_cluster::{ClusterIdentity, ReleaseState};

use crate::{ApplyReport, DeployErrorCode, HaltOutcome, HaltReport, ReleaseKey};

/// Exact subject of a deployment state transition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseSubject {
    /// Instance that owns the deployment guard.
    pub cluster: ClusterIdentity,
    /// Release selected on that instance.
    pub release: ReleaseKey,
}

/// Live operation state or its latest settled observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeployState {
    /// The latest observed Helm and workload state.
    Observed(ReleaseState),
    /// A guarded Helm install was dispatched.
    Creating,
    /// A guarded Helm upgrade was dispatched.
    Updating,
    /// A guarded Helm uninstall was dispatched.
    Halting,
}

/// The final result of one apply or halt operation.
#[derive(Clone, Debug)]
pub enum DeployCompletion {
    /// Ordered release reports or the code of a whole-plan refusal.
    Apply(Result<Vec<ApplyReport>, DeployErrorCode>),
    /// The retained halt report or the code of a whole-operation refusal.
    Halt(Result<HaltReport, DeployErrorCode>),
    /// The exact release removal outcome or stable refusal code.
    Remove(Result<HaltOutcome, DeployErrorCode>),
}
