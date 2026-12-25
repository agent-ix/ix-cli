// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped installation, recovery and contribution authority.

mod artifact;
mod candidate;
mod engine;
mod model;
mod store;

pub use artifact::{ArtifactLimits, LocalArtifacts};
pub use candidate::{ModuleCandidate, ModulePackage};
pub use engine::{
    ArtifactPin, InstallApproval, InstallPlan, Installer, LinkCandidate, ReceiptAction,
    ReceiptApproval, ReceiptEffect, ReceiptLease, ReceiptPlan, ScopePlan,
};
pub use model::{
    ActivationId, Admission, AdmissionContext, Admitted, ArtifactAccess, ArtifactOrigin,
    ArtifactProvider, ArtifactRequest, Authority, AuthorityRead, CommitPhase, ContributionBinding,
    FailurePoint, GenerationId, LifecycleCause, LifecycleCode, LifecycleControl, LifecycleError,
    ModuleListing, Publication, ReceiptId, TrustId, Uninterrupted,
};
