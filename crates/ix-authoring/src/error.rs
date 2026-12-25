// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable refusals of the author commands.

use std::io;

use ix_marketplace::lifecycle::{LifecycleCause, LifecycleCode, LifecycleError};
use ix_marketplace::{CatalogError, CatalogErrorCode};
use ix_module::manifest::{ManifestError, ManifestErrorCode};
use thiserror::Error;

/// Stable classification of an authoring refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthoringErrorCode {
    /// The module contract refused the manifest for this reason.
    AdmissionRejected(ManifestErrorCode),
    /// The installer's artifact rules refused the content.
    Artifact(LifecycleCode),
    /// Catalog metadata is invalid or could not be read or written.
    Catalog(CatalogErrorCode),
    /// A declared entrypoint has no executable permission.
    EntrypointNotExecutable,
    /// The module directory holds version control metadata.
    VersionControlPresent,
    /// The requested module directory exists.
    DestinationExists,
    /// The output directory is part of the module.
    OutputInsideModule,
    /// The marketplace index holds a different release of the same version.
    ReleaseConflict,
    /// The fixture file or one of its cases is invalid.
    FixtureInvalid,
    /// A declared command route has no fixture case.
    FixtureMissing,
    /// A fixture case did not produce its expected outcome.
    FixtureFailed,
    /// The host could not prepare to supervise a fixture.
    SupervisionUnavailable,
    /// An output file could not be written.
    OutputUnavailable,
}

impl AuthoringErrorCode {
    /// Returns the machine-readable spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AdmissionRejected(_) => LifecycleCode::AdmissionRejected.as_str(),
            Self::Artifact(code) => code.as_str(),
            Self::Catalog(code) => code.as_str(),
            Self::EntrypointNotExecutable => "entrypoint_not_executable",
            Self::VersionControlPresent => "version_control_present",
            Self::DestinationExists => "destination_exists",
            Self::OutputInsideModule => "output_inside_module",
            Self::ReleaseConflict => "release_conflict",
            Self::FixtureInvalid => "fixture_invalid",
            Self::FixtureMissing => "fixture_missing",
            Self::FixtureFailed => "fixture_failed",
            Self::SupervisionUnavailable => "supervision_unavailable",
            Self::OutputUnavailable => "output_unavailable",
        }
    }
}

/// Failure to create, inspect or package a module.
#[derive(Debug, Error)]
pub enum AuthoringError {
    /// The module contract refused the manifest.
    #[error("The module manifest was refused: {0}.")]
    Admission(#[from] ManifestError),
    /// The installer's artifact rules refused the content.
    #[error(transparent)]
    Artifact(#[from] LifecycleError),
    /// Catalog metadata is invalid or could not be read or written.
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// A declared entrypoint has no executable permission.
    #[error("Entrypoint `{0}` has no executable permission.")]
    EntrypointNotExecutable(String),
    /// The module directory holds version control metadata.
    #[error(
        "The module directory contains `.git`, which would become part of the package. Keep the module in a subdirectory of the repository."
    )]
    VersionControlPresent,
    /// The requested module directory exists.
    #[error("The module directory `{0}` already exists.")]
    DestinationExists(String),
    /// The output directory is part of the module.
    #[error("The output directory is inside the module directory.")]
    OutputInsideModule,
    /// The marketplace index holds a different release of the same version.
    #[error("The index already holds other content for {0}. Publish it as a new version.")]
    ReleaseConflict(String),
    /// The fixture file or one of its cases is invalid.
    #[error("{reason}")]
    FixtureInvalid {
        /// The offending case, when the file could be decoded.
        case: Option<String>,
        /// What to correct.
        reason: String,
    },
    /// A declared command route has no fixture case.
    #[error("Command `{0}` has no fixture case.")]
    FixtureMissing(String),
    /// A fixture case did not produce its expected outcome.
    #[error("Fixture case `{case}` failed: {reason}")]
    FixtureFailed {
        /// The failed case.
        case: String,
        /// The observed outcome.
        reason: String,
    },
    /// The host could not prepare to supervise a fixture.
    #[error("Could not prepare to supervise the fixture cases.")]
    Supervision(#[source] io::Error),
    /// An output file could not be written.
    #[error("Could not write the module output.")]
    Output(#[from] io::Error),
}

impl AuthoringError {
    /// Returns the failure's stable classification.
    #[must_use]
    pub fn code(&self) -> AuthoringErrorCode {
        match self {
            Self::Admission(error) => AuthoringErrorCode::AdmissionRejected(error.code()),
            Self::Artifact(error) => AuthoringErrorCode::Artifact(error.code()),
            Self::Catalog(error) => AuthoringErrorCode::Catalog(error.code()),
            Self::EntrypointNotExecutable(_) => AuthoringErrorCode::EntrypointNotExecutable,
            Self::VersionControlPresent => AuthoringErrorCode::VersionControlPresent,
            Self::DestinationExists(_) => AuthoringErrorCode::DestinationExists,
            Self::OutputInsideModule => AuthoringErrorCode::OutputInsideModule,
            Self::ReleaseConflict(_) => AuthoringErrorCode::ReleaseConflict,
            Self::FixtureInvalid { .. } => AuthoringErrorCode::FixtureInvalid,
            Self::FixtureMissing(_) => AuthoringErrorCode::FixtureMissing,
            Self::FixtureFailed { .. } => AuthoringErrorCode::FixtureFailed,
            Self::Supervision(_) => AuthoringErrorCode::SupervisionUnavailable,
            Self::Output(_) => AuthoringErrorCode::OutputUnavailable,
        }
    }

    /// Returns the entrypoint, route, case, release or directory that was refused.
    #[must_use]
    pub fn subject(&self) -> Option<&str> {
        match self {
            Self::EntrypointNotExecutable(name)
            | Self::DestinationExists(name)
            | Self::ReleaseConflict(name)
            | Self::FixtureMissing(name) => Some(name),
            Self::FixtureInvalid { case, .. } => case.as_deref(),
            Self::FixtureFailed { case, .. } => Some(case),
            _ => None,
        }
    }

    /// Returns the condition behind the code, when the code covers several.
    #[must_use]
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Admission(error) => Some(error.code().as_str()),
            Self::Artifact(error) => error.cause().map(LifecycleCause::as_str),
            _ => None,
        }
    }
}
