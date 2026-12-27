// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped installation, recovery and contribution authority.

mod admission;
mod artifact;
mod authority;
mod candidate;
mod catalog;
mod deployment;
mod engine;
mod events;
mod inputs;
mod installed;
#[cfg(test)]
mod invariant_tests;
mod invariants;
mod model;
mod receipt;
mod store;
pub(crate) mod window;

pub use window::{RollbackGuard, rollback_guard};
mod update;

pub(crate) use authority::FORMAT as AUTHORITY_FORMAT;
pub(crate) use store::FORMAT as GENERATION_FORMAT;

pub use admission::CanonicalAdmission;
pub use artifact::{ArtifactLimits, LocalArtifacts};
pub use authority::{
    AuthorityListing, AuthorityStore, GrantBinding, GrantDecision, GrantId, RegisteredApproval,
    Revocation, TrustDecision,
};
pub use candidate::{ModuleCandidate, ModulePackage};
pub use catalog::CatalogArtifacts;
pub use deployment::{
    DEPLOYMENT_FILE, DeploymentDefinition, MAX_DEPLOYMENT_INPUT_BYTES, ServerChart,
};
pub use engine::{
    ArtifactPin, InstallApproval, InstallPlan, Installer, LinkCandidate, MemberBinding,
    ReceiptAction, ReceiptApproval, ReceiptEffect, ReceiptLease, ReceiptPlan, ScopePlan,
};
pub use events::{
    InstallReport, ModuleLifecycleEvent, ModulePhase, ModuleReport, ModuleSubject, Observed,
    ScopePhase,
};
pub use inputs::{ModuleSecrets, NoModuleSecrets, module_config_file};
pub use installed::{InstalledModules, ModuleHost};
pub use model::{
    ActivationId, Admission, AdmissionContext, Admitted, ArtifactAccess, ArtifactOrigin,
    ArtifactProvider, ArtifactRequest, Authority, AuthorityRead, CommitPhase, ContributionBinding,
    FailurePoint, GenerationId, HistoryReason, LifecycleCause, LifecycleCode, LifecycleControl,
    LifecycleError, ModuleListing, Publication, ReceiptId, ReceiptState, TrustId, Uninterrupted,
};
pub use update::{
    ModuleMove, ModulePins, ModuleStanding, ModuleStatus, ModuleUpdate, Replaced, Resolve,
    UpdatePlanning, UpdateSelection, held_for, plan_update, standings,
};

#[cfg(all(test, unix))]
pub(crate) fn verify_package_for_test(
    staging: &std::path::Path,
    input: Box<dyn std::io::Read>,
    expected: &crate::ArtifactDigest,
    limits: ArtifactLimits,
) -> model::Result<()> {
    artifact::Stage::package(staging, input, expected, limits).map(drop)
}
