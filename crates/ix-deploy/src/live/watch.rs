// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Observe and restart one workload under a committed revision (FR-110 and FR-162).

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ix_cluster::{Executor, ReleaseDegraded, ReleaseState};
use ix_trace_rs::implements;
use serde_json::{Value, json};

use super::{DeployEvent, is_owned};
use crate::error::{conflict, unavailable};
use crate::kube::{Kube, object_version};
use crate::rollout::{self, RESTART, RolloutDetail};
use crate::{
    DeployError, DeployErrorCode, ObjectKey, Readiness, ReleaseKey, RenderScope, RestartEvidence,
    Rollout, WorkloadObservation, WorkloadRuntime,
};

const INTERVAL: Duration = Duration::from_millis(500);
/// Attempts to restart while the controller updates its own status.
const ATTEMPTS: usize = 5;

/// Runtime for the workloads of one release.
pub(super) struct Watcher<'a, E> {
    pub(super) executor: &'a E,
    pub(super) kube: Kube<'a>,
    pub(super) release: &'a ReleaseKey,
    pub(super) scope: &'a RenderScope,
    pub(super) revision: u64,
    /// Loaded image identity that requires a restart.
    pub(super) image: Option<&'a str>,
    pub(super) installed: Option<&'a str>,
    pub(super) limit: Duration,
    pub(super) events: &'a Sender<DeployEvent>,
    /// Last reported state of each workload.
    pub(super) reported: Mutex<BTreeMap<ObjectKey, ReleaseState>>,
    /// UID of each exact owned workload observation that needs a restart.
    pub(super) restart_eligible: Mutex<BTreeMap<ObjectKey, String>>,
}

impl<E: Executor> Watcher<'_, E> {
    fn read(&self, workload: &ObjectKey) -> Result<Value, DeployError> {
        self.kube
            .read(&workload.path())?
            .ok_or_else(|| unavailable("A rendered workload does not exist."))
    }

    fn evidence(&self, live: &Value) -> RestartEvidence {
        self.image.map_or(RestartEvidence::Complete, |image| {
            rollout::restart_evidence(live, self.revision, image, self.installed)
        })
    }

    /// Require every rendered init and regular container image to match the live template.
    fn selected_images_match(&self, workload: &ObjectKey, live: &Value) -> bool {
        self.scope
            .body(workload)
            .and_then(container_images)
            .zip(container_images(live))
            .is_some_and(|(selected, observed)| {
                selected
                    .iter()
                    .all(|(name, image)| observed.get(name) == Some(image))
            })
    }

    /// Report one workload with the state of all workloads of its release or child.
    ///
    /// A workload without an observation is pending.
    #[implements("FR-210-AC-1")]
    fn report(&self, workload: &ObjectKey, rollout: Rollout) {
        const PENDING: ReleaseState = ReleaseState::Degraded {
            reason: ReleaseDegraded::WorkloadPending,
        };
        let child = self
            .scope
            .workloads()
            .find(|(key, _)| *key == workload)
            .and_then(|(_, child)| child);
        // The lock is held for the send, so the last event has the last state.
        let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
        reported.insert(workload.clone(), rollout.state());
        let state = ReleaseState::of_workloads(
            self.scope
                .workloads()
                .filter(|(_, owner)| *owner == child)
                .map(|(key, _)| reported.get(key).copied().unwrap_or(PENDING)),
        )
        .unwrap_or(PENDING);
        // The receiver outlives every watcher.
        let _ = self.events.send(DeployEvent::Workload {
            release: self.release.clone(),
            child: child.cloned(),
            workload: workload.clone(),
            rollout,
            state,
        });
    }
}

impl<E: Executor + Sync> WorkloadRuntime for Watcher<'_, E> {
    #[implements("FR-110-AC-5", "FR-162-AC-1", "FR-162-AC-2")]
    fn observe(&self, workload: &ObjectKey) -> Result<WorkloadObservation, DeployError> {
        let deadline = self.executor.now() + self.limit;
        let mut reported = None;
        loop {
            self.executor.check_cancelled().map_err(|_| {
                DeployError::new(
                    DeployErrorCode::Interrupted,
                    "The rollout observation was interrupted.",
                )
            })?;
            let live = self.read(workload)?;
            if !is_owned(self.release, &live) {
                return Err(conflict(
                    "A rendered workload is no longer owned by its release.",
                ));
            }
            if self.image.is_some() && !self.selected_images_match(workload, &live) {
                return Err(conflict(
                    "A rendered workload no longer uses its selected container images.",
                ));
            }
            let restart = self.evidence(&live);
            if restart != RestartEvidence::Complete {
                let mut eligible = self
                    .restart_eligible
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if restart == RestartEvidence::Missing {
                    let uid = object_version(&live)
                        .ok_or_else(|| unavailable("A workload has no version."))?
                        .uid()
                        .to_owned();
                    eligible.insert(workload.clone(), uid);
                } else {
                    eligible.remove(workload);
                }
                return Ok(WorkloadObservation {
                    restart,
                    readiness: Readiness::Pending,
                });
            }
            self.restart_eligible
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(workload);
            let rollout = rollout::observe(self.kube, workload, &live)?;
            if reported != Some(rollout) {
                self.report(workload, rollout);
                reported = Some(rollout);
            }
            let readiness = match rollout.detail {
                RolloutDetail::Ready => Readiness::Ready,
                RolloutDetail::Failed(_) => Readiness::Failed,
                _ => Readiness::Pending,
            };
            if rollout.detail.is_final() || self.executor.now() >= deadline {
                return Ok(WorkloadObservation { restart, readiness });
            }
            self.executor.pause(INTERVAL);
        }
    }

    #[implements("FR-110-AC-3", "FR-110-AC-5")]
    fn restart(&self, workload: &ObjectKey) -> Result<(), DeployError> {
        let image = self
            .image
            .ok_or_else(|| conflict("No loaded image requires a restart."))?;
        let observed_uid = self
            .restart_eligible
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(workload)
            .cloned()
            .ok_or_else(|| conflict("A workload identity was not observed before its restart."))?;
        let patch = json!({"spec": {"template": {"metadata": {"annotations": {
            RESTART: rollout::restart_value(self.revision, image),
        }}}}});
        let mut result = Err(conflict("A workload changed before its restart."));
        for _ in 0..ATTEMPTS {
            let live = self.read(workload)?;
            let version =
                object_version(&live).ok_or_else(|| unavailable("A workload has no version."))?;
            // Only the exact object from the missing-restart observation is eligible.
            if !is_owned(self.release, &live)
                || version.uid() != observed_uid
                || !self.selected_images_match(workload, &live)
                || self.evidence(&live) != RestartEvidence::Missing
            {
                return result;
            }
            result = self
                .kube
                .merge(&workload.path(), patch.clone(), &version)
                .map(drop);
            match &result {
                Err(error) if error.code() == DeployErrorCode::Conflict => {}
                _ => return result,
            }
        }
        result
    }
}

/// Exact init and regular container names and references from one pod template.
fn container_images(object: &Value) -> Option<BTreeMap<(String, String), String>> {
    let pod = object.pointer("/spec/template/spec")?;
    let mut images = BTreeMap::new();
    for field in ["initContainers", "containers"] {
        let Some(containers) = pod.get(field) else {
            continue;
        };
        for container in containers.as_array()? {
            let name = container.get("name")?.as_str()?;
            let image = container.get("image")?.as_str()?;
            if images
                .insert((field.to_owned(), name.to_owned()), image.to_owned())
                .is_some()
            {
                return None;
            }
        }
    }
    (!images.is_empty()).then_some(images)
}
