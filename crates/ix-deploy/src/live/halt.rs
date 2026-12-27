// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Remove selected releases with only their own objects (FR-161).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::time::Duration;

use ix_cluster::{Executor, ReleaseDegraded, ReleaseState, ReleaseUnknown};
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::Serialize;
use serde_json::{Value, json};

use super::{DeployEvent, LiveSession, is_owned, metadata, recorded};
use crate::error::{conflict, unavailable};
use crate::gate::{Admission, Operation};
use crate::kube::object_version;
use crate::plan::{UNREADABLE, refusal};
use crate::revision::{self, Revision, RevisionState};
use crate::{
    DeployCompletion, DeployError, DeployErrorCode, DeployState, Effect, EffectKind, EffectOwner,
    ObjectKey, ObjectObservation, ReleaseKey, RenderMode, RenderScope, WritePrecondition,
    admit_effects,
};

const CLAIM_LIMIT: Duration = Duration::from_secs(120);
const INTERVAL: Duration = Duration::from_millis(500);
const VOLUMES: &str = "/api/v1/persistentvolumes";

/// One release that a halt selects.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HaltTarget {
    /// Release to remove.
    pub key: ReleaseKey,
    /// Name of the chart that the release must record.
    pub chart: String,
}

/// Final state of one selected release.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HaltOutcome {
    /// Its owned objects and revisions were removed.
    Removed,
    /// It was observed absent.
    Absent,
    /// It is still present or its state is not known.
    Failed,
}

/// Result for one selected release.
#[derive(Clone, Debug, Serialize)]
pub struct HaltRow {
    /// Selected release.
    pub key: ReleaseKey,
    /// Observed outcome.
    pub outcome: HaltOutcome,
    /// State that was observed last.
    pub state: ReleaseState,
    /// Stable diagnostic code of a failure.
    pub diagnostic: Option<&'static str>,
    /// Sanitized explanation of a failure.
    pub message: Option<String>,
    /// Recorded objects that remain, because of another owner or the policy `keep`.
    pub kept: Vec<ObjectKey>,
}

/// Result of a halt.
#[derive(Clone, Debug, Default, Serialize)]
pub struct HaltReport {
    /// One row for each selected release in halt order.
    pub releases: Vec<HaltRow>,
    /// Persistent volume claims that were deleted.
    pub claims: Vec<ObjectKey>,
    /// Released volumes whose claim reference was cleared.
    pub volumes: Vec<String>,
    /// Failure while claims or volumes were cleaned up.
    pub cleanup: Option<String>,
}

impl HaltReport {
    /// Whether every selected release is gone and the cleanup finished.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.cleanup.is_none()
            && self
                .releases
                .iter()
                .all(|row| row.outcome != HaltOutcome::Failed)
    }
}

impl<E: Executor + Sync> LiveSession<'_, '_, E> {
    /// Uninstall one exact release using the chart recorded in the guarded revision.
    ///
    /// # Errors
    /// Refuses uncertain release history or an unconfirmed uninstall.
    #[implements("FR-162-AC-13")]
    pub fn remove_release(&mut self, key: &ReleaseKey) -> Result<HaltOutcome, DeployError> {
        let result = self
            .privacy
            .require()
            .and_then(|()| self.check_helm())
            .and_then(|()| self.check_interrupted())
            .and_then(|()| self.uninstall(key, None, None, &mut Vec::new()));
        let state = match &result {
            Ok(HaltOutcome::Removed) => ReleaseState::Halted {},
            Ok(HaltOutcome::Absent) => ReleaseState::Absent {},
            Ok(HaltOutcome::Failed) | Err(_) => UNREADABLE,
        };
        self.observe_halt(key, state);
        self.progress
            .event(DeployEvent::Finished(DeployCompletion::Remove(
                result.as_ref().copied().map_err(DeployError::code),
            )));
        result
    }

    /// Remove the selected releases in order and, when requested, their volume claims.
    ///
    /// # Errors
    /// Refuses the whole halt when the Helm client is unsupported.
    #[implements("FR-161-AC-1", "FR-161-AC-4", "FR-210-AC-3")]
    pub fn halt(
        &mut self,
        releases: &[HaltTarget],
        delete_claims: bool,
    ) -> Result<HaltReport, DeployError> {
        let result = self.halt_releases(releases, delete_claims);
        self.progress
            .event(DeployEvent::Finished(DeployCompletion::Halt(
                result.as_ref().cloned().map_err(DeployError::code),
            )));
        result
    }

    fn halt_releases(
        &mut self,
        releases: &[HaltTarget],
        delete_claims: bool,
    ) -> Result<HaltReport, DeployError> {
        self.privacy.require()?;
        self.check_helm()?;
        let mut report = HaltReport::default();
        for target in releases {
            let mut kept = Vec::new();
            let result = self
                .check_interrupted()
                .and_then(|()| self.uninstall(&target.key, Some(&target.chart), None, &mut kept));
            let (outcome, error) = match result {
                Ok(outcome) => (outcome, None),
                Err(error) => (HaltOutcome::Failed, Some(error)),
            };
            let state = match outcome {
                HaltOutcome::Removed => ReleaseState::Halted {},
                HaltOutcome::Absent => ReleaseState::Absent {},
                HaltOutcome::Failed => self.remaining(target),
            };
            self.observe_halt(&target.key, state);
            report.releases.push(HaltRow {
                key: target.key.clone(),
                outcome,
                state,
                diagnostic: error.as_ref().map(|error| error.code().as_str()),
                message: error.map(|error| error.to_string()),
                kept,
            });
        }
        if delete_claims {
            let failed = report
                .releases
                .iter()
                .filter(|row| row.outcome == HaltOutcome::Failed)
                .map(|row| row.key.namespace().clone())
                .collect::<BTreeSet<_>>();
            let namespaces = releases
                .iter()
                .map(|target| target.key.namespace())
                .filter(|namespace| !failed.contains(namespace))
                .cloned()
                .collect::<BTreeSet<_>>();
            if let Err(error) = self.release_storage(&namespaces, &mut report) {
                report.cleanup = Some(error.to_string());
            }
            for row in &mut report.releases {
                row.kept.retain(|object| !report.claims.contains(object));
            }
        }
        Ok(report)
    }

    fn observe_halt(&mut self, key: &ReleaseKey, state: ReleaseState) {
        if let Some(previous) = self.event_states.remove(key) {
            self.transition(key, Some(previous), DeployState::Observed(state));
        }
    }

    /// The state of a release whose halt failed. A halt selects no intent.
    #[implements("FR-210-AC-3")]
    fn remaining(&self, HaltTarget { key, chart }: &HaltTarget) -> ReleaseState {
        let Ok(revisions) = self.revisions(key) else {
            return UNREADABLE;
        };
        match revision::current(chart, &revisions) {
            Err(reason) => ReleaseState::Unknown { reason },
            Ok(None) => ReleaseState::Absent {},
            Ok(Some(last)) if last.state == RevisionState::Failed => ReleaseState::Degraded {
                reason: ReleaseDegraded::HelmFailed,
            },
            Ok(Some(last)) => recorded(key, last, RenderMode::Uninstall)
                .and_then(|scope| self.workloads(key, &scope, last))
                .unwrap_or(UNREADABLE),
        }
    }

    #[implements("FR-161-AC-3", "FR-161-AC-8")]
    pub(super) fn uninstall(
        &mut self,
        key: &ReleaseKey,
        expected_chart: Option<&str>,
        expected_tunnel: Option<&super::TunnelRevision>,
        kept: &mut Vec<ObjectKey>,
    ) -> Result<HaltOutcome, DeployError> {
        let revisions = self.revisions(key)?;
        if let Some(expected) = expected_tunnel
            && !revisions
                .last()
                .is_some_and(|revision| expected.matches(revision))
        {
            return Err(conflict(
                "The observed tunnel release revision changed before admission.",
            ));
        }
        let Some(last) = revisions.last() else {
            return Ok(HaltOutcome::Absent);
        };
        let chart = expected_chart
            .or_else(|| last.record.chart().filter(|name| !name.is_empty()))
            .ok_or_else(|| refusal(key, ReleaseUnknown::ForeignOwner))?;
        if revision::current(chart, &revisions).err() == Some(ReleaseUnknown::ForeignOwner) {
            return Err(refusal(key, ReleaseUnknown::ForeignOwner));
        }
        let scope = recorded(key, last, RenderMode::Uninstall)?;
        let hooks = recorded_hooks(key, last)?;
        let observed = self.observe_objects(key, scope.objects(), &hooks)?;
        let effects = admit_effects(removals(key, &scope, &observed.states, kept))?;
        self.remove_former(key, &revisions, &scope, kept)?;
        let args = [
            "uninstall",
            key.name().as_str(),
            "--namespace",
            key.namespace().as_str(),
            "--kube-context",
            self.guard.context().name(),
        ]
        .map(OsString::from);
        self.guarded(
            Admission {
                release: key,
                scope: &scope,
                previous: None,
                effects,
                contents: observed.contents,
                revisions,
                operation: Operation::Uninstall,
            },
            args.to_vec(),
            None,
            DeployState::Halting,
        )?;
        if self.revisions(key)?.is_empty() {
            Ok(HaltOutcome::Removed)
        } else {
            Err(DeployError::new(
                DeployErrorCode::Indeterminate,
                "The release still has a recorded revision.",
            ))
        }
    }

    /// Delete owned objects that only a revision before the last one records.
    #[implements("FR-161-AC-3")]
    fn remove_former(
        &self,
        key: &ReleaseKey,
        revisions: &[Revision],
        last: &RenderScope,
        kept: &mut Vec<ObjectKey>,
    ) -> Result<(), DeployError> {
        let deployed = revisions
            .iter()
            .rposition(|revision| revision.state == RevisionState::Deployed)
            .unwrap_or_default();
        let mut former = BTreeSet::new();
        for revision in revisions.iter().skip(deployed) {
            let scope = recorded(key, revision, RenderMode::Uninstall)?;
            former.extend(
                scope
                    .objects()
                    .filter(|object| scope.hook(object).is_none() && !last.contains(object))
                    .cloned(),
            );
        }
        for object in former {
            self.check_interrupted()?;
            let path = object.path();
            let Some(live) = self.kube.read(&path)? else {
                continue;
            };
            if is_owned(key, &live) && !is_retained(&live) {
                self.kube.remove(&path, &live)?;
            } else {
                kept.push(object);
            }
        }
        Ok(())
    }

    pub(super) fn check_interrupted(&self) -> Result<(), DeployError> {
        self.executor.check_cancelled().map_err(|_| interrupted())
    }

    /// Delete the claims of halted namespaces and free the volumes that they used.
    #[implements("FR-161-AC-5", "FR-161-AC-9")]
    fn release_storage(
        &self,
        namespaces: &BTreeSet<Namespace>,
        report: &mut HaltReport,
    ) -> Result<(), DeployError> {
        let mut deleted = BTreeMap::new();
        for namespace in namespaces {
            self.check_interrupted()?;
            let prototype =
                ObjectKey::try_new("v1", "PersistentVolumeClaim", namespace.clone(), "x")?;
            for claim in self.kube.list(&prototype.collection(), None)? {
                let key = claim
                    .pointer("/metadata/name")
                    .and_then(Value::as_str)
                    .and_then(|name| prototype.named(name))
                    .ok_or_else(|| unavailable("A volume claim has no valid name."))?;
                let version = object_version(&claim)
                    .ok_or_else(|| unavailable("A volume claim has no version."))?;
                self.check_interrupted()?;
                self.kube.remove(&key.path(), &claim)?;
                deleted.insert(key.clone(), version.uid().to_owned());
                report.claims.push(key);
            }
        }
        let deadline = self.executor.now() + CLAIM_LIMIT;
        while self.claims_remain(&deleted)? || self.volumes_bound(&deleted)? {
            self.check_interrupted()?;
            if self.executor.now() >= deadline {
                return Err(unavailable("A deleted volume claim is still in use."));
            }
            self.executor.pause(INTERVAL);
        }
        for volume in self.kube.list(VOLUMES, None)? {
            let text = |pointer: &str| volume.pointer(pointer).and_then(Value::as_str);
            let halted = text("/spec/claimRef/namespace")
                .is_some_and(|claimed| namespaces.iter().any(|name| name.as_str() == claimed));
            if !halted || text("/status/phase") != Some("Released") {
                continue;
            }
            let (Some(name), Some(version)) = (text("/metadata/name"), object_version(&volume))
            else {
                return Err(conflict("A released volume has no version."));
            };
            self.check_interrupted()?;
            self.kube.merge(
                &format!("{VOLUMES}/{name}"),
                json!({"spec": {"claimRef": null}}),
                &version,
            )?;
            report.volumes.push(name.to_owned());
        }
        Ok(())
    }

    fn claims_remain(&self, deleted: &BTreeMap<ObjectKey, String>) -> Result<bool, DeployError> {
        for (key, uid) in deleted {
            let present = self.kube.read(&key.path())?;
            if present
                .as_ref()
                .and_then(|claim| claim.pointer("/metadata/uid"))
                .and_then(Value::as_str)
                == Some(uid)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn volumes_bound(&self, deleted: &BTreeMap<ObjectKey, String>) -> Result<bool, DeployError> {
        Ok(!deleted.is_empty()
            && self.kube.list(VOLUMES, None)?.iter().any(|volume| {
                let text = |pointer: &str| volume.pointer(pointer).and_then(Value::as_str);
                text("/status/phase") == Some("Bound")
                    && text("/spec/claimRef/uid")
                        .is_some_and(|uid| deleted.values().any(|claim| claim == uid))
            }))
    }
}

/// Whether the chart asks Helm to keep this object.
fn is_retained(object: &Value) -> bool {
    metadata(object, "annotations", "helm.sh/resource-policy")
        .is_some_and(|policy| policy.trim().eq_ignore_ascii_case("keep"))
}

/// Effects that delete the owned objects of a release and run its deletion hooks.
///
/// Objects that the release does not own or that Helm retains are added to `kept`.
fn removals(
    key: &ReleaseKey,
    scope: &RenderScope,
    states: &BTreeMap<ObjectKey, ObjectObservation>,
    kept: &mut Vec<ObjectKey>,
) -> Vec<Effect> {
    let owner = EffectOwner::Release(key.clone());
    let mut effects = Vec::new();
    for (object, state) in states {
        let hook = scope.hook(object).is_some();
        let mut effect = Effect {
            key: object.clone(),
            kind: EffectKind::Create,
            owner: owner.clone(),
            live_owner: None,
            precondition: WritePrecondition::Absent,
            failed_hook: false,
            content: scope.content(object),
        };
        match state {
            ObjectObservation::Absent if hook => effects.push(effect),
            ObjectObservation::Absent => {}
            ObjectObservation::Present {
                owner: live_owner, ..
            } if !hook
                && (live_owner.as_ref() != Some(&owner)
                    || scope.body(object).is_some_and(is_retained)) =>
            {
                kept.push(object.clone());
            }
            ObjectObservation::Present {
                owner: live_owner,
                version,
                failed_hook,
            } => {
                effects.push(Effect {
                    key: object.clone(),
                    kind: if hook {
                        EffectKind::DeleteFailedHook
                    } else {
                        EffectKind::Prune
                    },
                    owner: owner.clone(),
                    live_owner: live_owner.clone(),
                    precondition: WritePrecondition::Exact(version.clone()),
                    failed_hook: *failed_hook,
                    content: None,
                });
                if hook {
                    effect.content = scope.content(object);
                    effects.push(effect);
                }
            }
        }
    }
    effects
}

fn recorded_hooks(
    key: &ReleaseKey,
    revision: &Revision,
) -> Result<BTreeSet<ObjectKey>, DeployError> {
    let scope = recorded(key, revision, RenderMode::Uninstall)?;
    Ok(scope
        .objects()
        .filter(|object| scope.hook(object).is_some())
        .cloned()
        .collect())
}

fn interrupted() -> DeployError {
    DeployError::new(DeployErrorCode::Interrupted, "The halt was interrupted.")
}
