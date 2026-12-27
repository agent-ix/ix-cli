// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Typed observations at the admission, publication and recovery boundaries.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;

use ix_lifecycle::{EventSink, Transition};
use ix_trace_rs::implements;
use serde::Serialize;

use super::model::Result;
use super::store::Snapshot;
use super::{
    Admission, ArtifactAccess, FailurePoint, GenerationId, InstallApproval, InstallPlan, Installer,
    LifecycleCode, LifecycleControl, LinkCandidate, ModuleListing, Publication, ReceiptApproval,
    ReceiptId, ReceiptPlan,
};
use crate::{ArtifactIdentity, CatalogSourceId, ModuleId, ModuleOrigin, ReviewRecord};

/// A locked artifact, qualified by its receipt once one has been issued.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleSubject {
    /// Exact immutable selection, without a provider location or grant.
    pub artifact: ArtifactIdentity,
    /// Absent during discovery and verification.
    pub receipt: Option<ReceiptId>,
}

/// Evidence for one artifact in the current operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModulePhase {
    /// No artifact has yet been established in this operation.
    Unseen,
    /// A validated lock identified the artifact before admission.
    Discovered,
    /// Checked content passed static admission.
    Verified,
    /// The authoritative generation first retained this receipt.
    Installed,
    /// The generation selects this exact receipt.
    Active,
    /// Another receipt displaced this selection.
    Superseded,
    /// A pinned writer retained this receipt without recording its history.
    Unknown,
    /// The generation no longer contains this receipt.
    Removed,
}

/// Durable evidence for one install scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopePhase {
    /// No enrollment exists.
    NeverEnrolled,
    /// A confirmed reference with its intent retired.
    Settled(GenerationId),
    /// The reference is confirmed and no intent is visible, pending directory sync.
    RetirementPending(GenerationId),
    /// Repair saw this reference without an intent. Its prior sync history is unknown.
    Observed(GenerationId),
    /// A durable intent protects publication of this successor.
    Publishing(GenerationId),
    /// The writer released a scope whose intent remains.
    Uncertain,
}

/// Successful catalog installation and the provenance shown in its approved plan.
#[derive(Clone, Debug, Serialize)]
pub struct InstallReport {
    plan: Vec<InstallProvenance>,
    #[serde(flatten)]
    publication: Publication,
}

#[derive(Clone, Debug, Serialize)]
struct InstallProvenance {
    module: ModuleId,
    version: semver::Version,
    publisher: String,
    source: CatalogSourceId,
    party: ModuleOrigin,
    review: Option<ReviewRecord>,
}

impl InstallReport {
    /// Projects the approved selection and the resulting durable publication.
    #[must_use]
    #[implements("FR-202-AC-1", "FR-202-AC-3", "FR-202-AC-4", "FR-202-AC-5")]
    pub fn new(plan: &InstallPlan, publication: Publication) -> Self {
        let provenance = plan
            .requests()
            .map(|request| {
                let identity = request.identity;
                InstallProvenance {
                    module: identity.module.clone(),
                    version: identity.version.clone(),
                    publisher: identity.module.publisher().to_owned(),
                    source: identity.source.clone(),
                    party: plan.party(identity),
                    review: plan.review(&identity.module).cloned(),
                }
            })
            .collect();
        Self {
            plan: provenance,
            publication,
        }
    }

    /// Returns the durable publication for human-readable rendering.
    #[must_use]
    pub const fn publication(&self) -> &Publication {
        &self.publication
    }
}

/// Credential-free terminal data for one module operation.
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum ModuleReport {
    /// Installation with the exact catalog plan's public provenance.
    Installed(InstallReport),
    /// The same publication returned by the writer.
    Published(Publication),
    /// A status read from a single authoritative snapshot.
    Listed(Vec<ModuleListing>),
    /// Only proven commits survive a failure.
    Failed {
        /// Stable operation code.
        code: LifecycleCode,
        /// Last durable effect, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        committed: Option<Publication>,
    },
}

/// Observations from a single lifecycle operation, in evidence order.
#[derive(Clone, Debug)]
pub enum ModuleLifecycleEvent {
    /// A selection or receipt changed.
    Module(Transition<ModuleSubject, ModulePhase>),
    /// The subject is the opaque scope key, never its path.
    Scope(Transition<[u8; 32], ScopePhase>),
    /// A provider supplied a package stream for this selection.
    Download(ArtifactIdentity),
    /// Exactly one terminal report.
    Finished(ModuleReport),
}

pub(super) fn module(
    artifact: &ArtifactIdentity,
    receipt: Option<ReceiptId>,
    from: ModulePhase,
    to: ModulePhase,
) -> ModuleLifecycleEvent {
    ModuleLifecycleEvent::Module(Transition::new(
        ModuleSubject {
            artifact: artifact.clone(),
            receipt,
        },
        from,
        to,
    ))
}

pub(super) fn scope(key: [u8; 32], from: ScopePhase, to: ScopePhase) -> ModuleLifecycleEvent {
    ModuleLifecycleEvent::Scope(Transition::new(key, from, to))
}

/// Only a durable reference can give a proposed receipt transition authority.
/// A retirement failure carries that evidence even when the operation failed.
pub(super) fn committed(
    control: &dyn LifecycleControl,
    result: &Result<Publication>,
    changes: Vec<ModuleLifecycleEvent>,
) {
    if result.is_ok()
        || result
            .as_ref()
            .is_err_and(|error| error.code() == LifecycleCode::RetirementUnconfirmed)
    {
        for change in changes {
            control.record(change);
        }
    }
}

/// Only the v1 active set can prove an old receipt's state. During the same
/// operation the observer can also prove a transition from a fresh installation.
pub(super) fn previous(snapshot: &Snapshot, receipt: ReceiptId) -> ModulePhase {
    if snapshot.active.iter().any(|entry| entry.receipt == receipt) {
        ModulePhase::Active
    } else {
        ModulePhase::Unknown
    }
}

/// Observes durable effects in order. The host sink must enqueue or project
/// immediately and must never reenter the installer while a writer owns the scope.
pub struct Observed<'run, 'a, A: Admission> {
    installer: &'run Installer<'a, A>,
    sink: &'run mut dyn EventSink<ModuleLifecycleEvent>,
}

impl<'a, A: Admission> Installer<'a, A> {
    /// Attaches the host sink to a lifecycle operation.
    pub fn observed<'run>(
        &'run self,
        sink: &'run mut dyn EventSink<ModuleLifecycleEvent>,
    ) -> Observed<'run, 'a, A> {
        Observed {
            installer: self,
            sink,
        }
    }
}

struct Observer<'a> {
    control: &'a dyn LifecycleControl,
    sink: RefCell<&'a mut dyn EventSink<ModuleLifecycleEvent>>,
    installed: RefCell<BTreeSet<ReceiptId>>,
}

impl LifecycleControl for Observer<'_> {
    fn cancelled(&self) -> bool {
        self.control.cancelled()
    }

    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        self.control.checkpoint(point)
    }

    fn record(&self, mut event: ModuleLifecycleEvent) {
        if let ModuleLifecycleEvent::Module(change) = &mut event
            && let Some(receipt) = change.subject.receipt
        {
            if change.to == ModulePhase::Installed {
                self.installed.borrow_mut().insert(receipt);
            } else if change.from == ModulePhase::Unknown
                && self.installed.borrow().contains(&receipt)
            {
                change.from = ModulePhase::Installed;
            }
        }
        self.sink.borrow_mut().emit(event);
    }
}

#[implements(
    "FR-207-AC-1",
    "FR-207-AC-2",
    "FR-207-AC-3",
    "FR-207-AC-4",
    "FR-207-AC-5"
)]
impl<A: Admission> Observed<'_, '_, A> {
    fn publish(
        &mut self,
        control: &dyn LifecycleControl,
        run: impl FnOnce(&Installer<'_, A>, &dyn LifecycleControl) -> Result<Publication>,
        success: impl FnOnce(Publication) -> ModuleReport,
    ) -> Result<Publication> {
        let observer = Observer {
            control,
            installed: RefCell::default(),
            sink: RefCell::new(self.sink),
        };
        let result = run(self.installer, &observer);
        self.finish(result, success)
    }

    fn finish<T: Clone>(
        &mut self,
        result: Result<T>,
        success: impl FnOnce(T) -> ModuleReport,
    ) -> Result<T> {
        let report = match &result {
            Ok(value) => success(value.clone()),
            Err(error) => ModuleReport::Failed {
                code: error.code(),
                committed: error.committed().cloned(),
            },
        };
        self.sink.emit(ModuleLifecycleEvent::Finished(report));
        result
    }

    /// Runs [`Installer::install`] and reports its exact outcome.
    ///
    /// # Errors
    /// Preserves the installer's refusal or partial publication.
    pub fn install(
        &mut self,
        plan: &InstallPlan,
        approval: &InstallApproval,
        link: Option<LinkCandidate>,
        access: ArtifactAccess,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        self.publish(
            control,
            |installer, observer| installer.install(plan, approval, link, access, observer),
            |publication| match plan.origin() {
                super::ArtifactOrigin::Catalog => {
                    ModuleReport::Installed(InstallReport::new(plan, publication))
                }
                super::ArtifactOrigin::Link { .. } => ModuleReport::Published(publication),
            },
        )
    }

    /// Runs [`Installer::rollback`] with revalidated receipt authority.
    ///
    /// # Errors
    /// Preserves the original rollback error.
    pub fn rollback(
        &mut self,
        plan: &ReceiptPlan,
        approval: &ReceiptApproval,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        self.publish(
            control,
            |installer, observer| installer.rollback(plan, approval, observer),
            ModuleReport::Published,
        )
    }

    /// Runs [`Installer::uninstall`] for an approved selection.
    ///
    /// # Errors
    /// Preserves the original uninstall error.
    pub fn uninstall(
        &mut self,
        plan: &ReceiptPlan,
        approval: &ReceiptApproval,
        control: &dyn LifecycleControl,
    ) -> Result<Publication> {
        self.publish(
            control,
            |installer, observer| installer.uninstall(plan, approval, observer),
            ModuleReport::Published,
        )
    }

    /// Runs [`Installer::repair`] against only the observed reference.
    ///
    /// # Errors
    /// Preserves the original repair error.
    pub fn repair(&mut self, control: &dyn LifecycleControl) -> Result<Publication> {
        self.publish(
            control,
            |installer, observer| installer.repair(observer),
            ModuleReport::Published,
        )
    }

    /// Reports [`Installer::list`] without replaying transitions.
    ///
    /// # Errors
    /// Preserves the original scoped read error.
    pub fn list(&mut self) -> Result<Vec<ModuleListing>> {
        self.finish(self.installer.list(), ModuleReport::Listed)
    }
}
