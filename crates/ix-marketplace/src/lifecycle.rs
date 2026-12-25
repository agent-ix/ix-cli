// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Scoped installation, recovery and contribution authority.

mod admission;
mod artifact;
mod authority;
mod candidate;
mod catalog;
mod engine;
mod inputs;
mod installed;
mod model;
mod store;

pub use admission::CanonicalAdmission;
pub use artifact::{ArtifactLimits, LocalArtifacts};
pub use authority::{
    AuthorityListing, AuthorityStore, GrantBinding, GrantDecision, GrantId, Revocation,
    TrustDecision,
};
pub use candidate::{ModuleCandidate, ModulePackage};
pub use catalog::CatalogArtifacts;
pub use engine::{
    ArtifactPin, InstallApproval, InstallPlan, Installer, LinkCandidate, ReceiptAction,
    ReceiptApproval, ReceiptEffect, ReceiptLease, ReceiptPlan, ScopePlan,
};
pub use inputs::{ModuleSecrets, NoModuleSecrets, module_config_file};
pub use installed::{InstalledModules, ModuleHost};
pub use model::{
    ActivationId, Admission, AdmissionContext, Admitted, ArtifactAccess, ArtifactOrigin,
    ArtifactProvider, ArtifactRequest, Authority, AuthorityRead, CommitPhase, ContributionBinding,
    FailurePoint, GenerationId, LifecycleCause, LifecycleCode, LifecycleControl, LifecycleError,
    ModuleListing, Publication, ReceiptId, TrustId, Uninterrupted,
};
