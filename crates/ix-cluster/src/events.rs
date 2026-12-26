// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Typed observations of cluster lifecycle operations.

use ix_lifecycle::Transition;

use crate::{
    ClusterIdentity, ClusterStatus, ErrorCode, InitProgress, InitReport, LocalReport, MemberReport,
};

/// State evidenced by a power operation on one cluster instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PowerState {
    /// This operation holds the lease and is stopping members.
    Halting,
    /// This operation holds the lease and is starting members or waiting for the API.
    Starting,
    /// All members were verified stopped.
    Halted,
    /// The API, all members, Kubernetes nodes and workloads were verified healthy.
    Ready,
    /// A selected member or the API failed to reach readiness.
    Degraded,
}

/// Safe terminal power evidence, including partial results on refusal or interruption.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PowerCompletion {
    /// Member observations retained for rendering.
    pub nodes: Vec<MemberReport>,
    /// Reachability result for a start, absent for a stop.
    pub api_ready: Option<bool>,
    /// Stable error or incomplete observation classification.
    pub code: Option<ErrorCode>,
}

/// The report retained by the final event of a cluster operation.
#[derive(Debug)]
pub enum ClusterCompletion {
    /// Cluster power result.
    Power(PowerCompletion),
    /// Read-only report or stable read error.
    Status(Result<ClusterStatus, ErrorCode>),
    /// Complete inventory or the stable code of an interrupted read.
    Inventory(Result<LocalReport, ErrorCode>),
    /// Bootstrap guidance or the stable code of the failed phase.
    Init(Result<InitReport, ErrorCode>),
}

/// One typed, evidence-backed cluster observation.
#[derive(Debug)]
pub enum ClusterEvent {
    /// The observed power state changed. The prior state may be unobserved.
    State(Transition<ClusterIdentity, Option<PowerState>>),
    /// One reported bootstrap phase observation.
    Phase(InitProgress),
    /// One selected member's outcome.
    Member(MemberReport),
    /// An optional follow-up failed with this stable code.
    Warning(ErrorCode),
    /// The operation's final report.
    Finished(ClusterCompletion),
}
