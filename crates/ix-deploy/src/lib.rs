// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local deployment plans, previews and guarded apply (FR-105 through FR-114).

#![forbid(unsafe_code)]

mod constraint;
mod credentials;
mod effects;
mod error;
mod gate;
mod grant;
mod helm;
mod image;
mod kube;
mod lifecycle;
mod live;
mod local_image;
mod makefile;
mod materialize;
mod module;
mod openshell;
mod operator;
mod patch;
mod plan;
mod render;
mod revision;
mod rollout;
mod scalars;
mod source;
mod source_image;
mod values;
mod workload;

pub use credentials::{CredentialRequirement, SecretContract};
pub use effects::{
    ConditionalApi, Effect, EffectKind, EffectOwner, EffectSet, ObjectKey, ObjectObservation,
    ObjectVersion, SecretDestination, SecretWrites, WritePrecondition, admit_effects,
    admit_secrets, plan_helm_effects, plan_secret_writes,
};
pub use error::{DeployError, DeployErrorCode};
pub use helm::{Helm, HelmUpgrade, PreviewMode};
pub use image::{
    AdmittedChart, ImageOptions, ImagePackage, ServerPackage, bundled_releases, chart_label,
    plan_image, plan_server,
};
pub use lifecycle::{DeployCompletion, DeployState, ReleaseSubject};
pub use live::{
    DeployEvent, DeployPhase, DeployProgress, HaltOutcome, HaltReport, HaltRow, HaltTarget,
    LiveOptions, LiveParts, LiveSession, TunnelRevision,
};
pub use local_image::{
    LocalImageRuntime, NodeImage, NodeLoad, NodeLoadReport, reconcile_local_image,
};
pub use materialize::CredentialSource;
pub use module::{ModuleAuthority, ModulePlanError, ModuleReceipts, ModuleServers, ProfilePin};
pub use plan::{
    ApplyReport, ApplySession, Change, ChildPreview, DesiredRelease, ImageChange, Intent, Outcome,
    Plan, PreparedImage, Preview, ReleaseKey, ReleaseName, ReleaseObservation, Stage,
};
pub use render::{Content, HookDeletion, RenderMode, RenderScope};
pub use rollout::{Rollout, RolloutDetail};
pub use source::{SourceOptions, SourceRequest, plan_source};
pub use values::{Values, read_values};
pub use workload::{
    Readiness, RestartEvidence, WorkloadObservation, WorkloadReport, WorkloadRuntime,
    WorkloadState, reconcile_workloads,
};

#[cfg(any(test, feature = "synthetic"))]
#[doc(hidden)]
pub mod synthetic;
#[cfg(test)]
mod tests;
#[cfg(all(test, windows))]
#[path = "windows_tests.rs"]
mod windows_tests;
