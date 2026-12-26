// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Observation-led workload restart and readiness (FR-106, FR-107, FR-110 and FR-111).

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use ix_trace_rs::implements;
use serde::Serialize;

use crate::{DeployError, ObjectKey, ReleaseName, RenderScope};

/// Evidence that a workload already restarted for the selected revision and image.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestartEvidence {
    /// The exact restart was observed.
    Complete,
    /// The workload was observed without that restart.
    Missing,
    /// The observed state fits more than one restart history.
    Ambiguous,
}

/// Rollout state of one observed workload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Readiness {
    /// The rollout for the selected revision is available.
    Ready,
    /// The rollout reached a terminal failure.
    Failed,
    /// The rollout did not finish within the provider's observation deadline.
    Pending,
}

/// One read of a workload's restart and rollout state.
#[derive(Clone, Debug)]
pub struct WorkloadObservation {
    /// Restart evidence for the selected revision and image.
    pub restart: RestartEvidence,
    /// Rollout state.
    pub readiness: Readiness,
    /// Server UID that belonged to this exact workload observation.
    pub object_uid: Option<String>,
}

/// Exact target-bound workload operations for one committed revision.
///
/// Several watchers call this at once, each for a different workload.
pub trait WorkloadRuntime: Sync {
    /// Observe one rendered workload.
    ///
    /// # Errors
    /// Fails when the exact workload cannot be read.
    fn observe(&self, workload: &ObjectKey) -> Result<WorkloadObservation, DeployError>;

    /// Restart one rendered workload for the selected revision and image.
    ///
    /// # Errors
    /// Fails when the workload changed or completion was not confirmed.
    fn restart(&self, workload: &ObjectKey, observed_uid: Option<&str>) -> Result<(), DeployError>;
}

/// Final state of one workload under a committed release.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadState {
    /// The required restart and rollout were verified.
    Ready,
    /// The rollout failed or missed its deadline.
    Failed,
    /// Restart or rollout state could not be established.
    Indeterminate,
}

/// Result for one rendered workload.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct WorkloadReport {
    /// Exact workload.
    pub workload: ObjectKey,
    /// Bundled child that renders it, when the release is an umbrella.
    pub child: Option<ReleaseName>,
    /// Observed state.
    pub state: WorkloadState,
}

/// Apply missing restarts, then observe every rendered workload.
///
/// A completed restart is kept and an ambiguous one is never repeated. One
/// workload's failure does not stop its siblings. At most `watchers` workloads are
/// observed at once.
#[implements(
    "FR-106-AC-3",
    "FR-107-AC-1",
    "FR-110-AC-3",
    "FR-110-AC-5",
    "FR-111-AC-2"
)]
pub fn reconcile_workloads(
    runtime: &impl WorkloadRuntime,
    scope: &RenderScope,
    restart: bool,
    watchers: NonZeroUsize,
) -> Vec<WorkloadReport> {
    let workloads = scope.workloads().collect::<Vec<_>>();
    let next = AtomicUsize::new(0);
    let watch = || {
        let mut states = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some((workload, _)) = workloads.get(index) else {
                return states;
            };
            let state = reconcile(runtime, workload, restart);
            states.push((index, state.unwrap_or(WorkloadState::Indeterminate)));
        }
    };
    let states = thread::scope(|threads| {
        let started = (0..watchers.get().min(workloads.len()))
            .map(|_| threads.spawn(watch))
            .collect::<Vec<_>>();
        started
            .into_iter()
            .flat_map(|watcher| watcher.join().unwrap_or_default())
            .collect::<BTreeMap<_, _>>()
    });
    workloads
        .iter()
        .enumerate()
        .map(|(index, (workload, child))| WorkloadReport {
            workload: (*workload).clone(),
            child: child.cloned(),
            // A watcher that ended early leaves its workload without evidence.
            state: states
                .get(&index)
                .copied()
                .unwrap_or(WorkloadState::Indeterminate),
        })
        .collect()
}

fn reconcile(
    runtime: &impl WorkloadRuntime,
    workload: &ObjectKey,
    restart: bool,
) -> Result<WorkloadState, DeployError> {
    let mut observed = runtime.observe(workload)?;
    if restart && observed.restart == RestartEvidence::Missing {
        // The next observation decides the result, including after a lost reply.
        let sent = runtime.restart(workload, observed.object_uid.as_deref());
        observed = runtime.observe(workload)?;
        if observed.restart == RestartEvidence::Missing {
            return Ok(match sent {
                Err(error) if !error.code().uncertain() => WorkloadState::Failed,
                _ => WorkloadState::Indeterminate,
            });
        }
    }
    if restart && observed.restart == RestartEvidence::Ambiguous {
        return Ok(WorkloadState::Indeterminate);
    }
    Ok(match observed.readiness {
        Readiness::Ready => WorkloadState::Ready,
        Readiness::Failed | Readiness::Pending => WorkloadState::Failed,
    })
}
