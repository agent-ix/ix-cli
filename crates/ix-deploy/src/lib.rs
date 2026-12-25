// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local deployment plans, previews and guarded apply (FR-105 through FR-114).

#![forbid(unsafe_code)]

mod credentials;
mod effects;
mod error;
mod helm;
mod image;
mod local_image;
mod plan;
mod source;
mod values;

pub use credentials::SecretContract;
pub use effects::{
    Effect, EffectKind, EffectOwner, EffectSet, ObjectKey, ObjectObservation, ObjectVersion,
    SecretDestination, WritePrecondition, admit_effects, admit_secrets, plan_helm_effects,
};
pub use error::{DeployError, DeployErrorCode};
pub use helm::{Helm, HelmUpgrade, RenderScope};
pub use image::{ImageOptions, ImagePackage, plan_image};
pub use local_image::{
    LocalImageRuntime, NodeImage, NodeLoad, NodeLoadReport, reconcile_local_image,
};
pub use plan::{
    ApplyReport, ApplySession, Change, ChildPreview, DesiredRelease, ImageChange, Intent, Outcome,
    Plan, Preview, ReleaseKey, ReleaseName, ReleaseObservation, Stage,
};
pub use source::{SourceOptions, SourceRequest, plan_source};
pub use values::{Values, read_values};

#[cfg(test)]
mod tests;
