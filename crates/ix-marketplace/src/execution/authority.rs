// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The boundary between command execution and the installer's authority records.

use std::path::Path;

use ix_module::manifest::CommandRoute;
use ix_module::protocol::{BrokerFailure, Operation};
use ix_trace_rs::implements;

use super::broker::OperationGrant;
use super::error::ExecutionError;
use super::supervise::Supervised;
use crate::ModuleOrigin;

/// Current authority for one registered command root.
///
/// An implementation is bound to the exact receipt, activation and contribution
/// that were registered. It revalidates that binding on every call.
pub trait RouteAuthority {
    /// Decision for this installed artifact before a command starts.
    #[must_use]
    fn withdrawal(&self) -> Option<crate::Withdrawal> {
        None
    }

    /// Variables explicitly approved for this command root.
    fn assigned_environment(&self) -> &[crate::VariablePattern] {
        &[]
    }

    /// Who vouches for the registered module.
    fn origin(&self) -> ModuleOrigin;

    /// Start `route` while holding the short authorization lease.
    ///
    /// Confirm the binding, artifact trust and the route's `requires_config` and
    /// `requires_secrets` declarations, then call `start` once with the pinned
    /// artifact directory. Release the lease when `start` returns, and return the
    /// artifact pin. The host keeps the pin until the child exits.
    ///
    /// # Errors
    ///
    /// Return the reason without calling `start` when authority is absent.
    fn launch(
        &self,
        route: &CommandRoute,
        start: &mut dyn FnMut(&Path),
    ) -> Result<Box<dyn RetainedArtifact>, BrokerFailure>;

    /// Start one mediated operation while holding a new short authorization lease.
    ///
    /// Confirm the binding and find the current grant for `operation` on the exact
    /// command path, then call `start` once with that grant. Release the lease when
    /// `start` returns. Earlier calls confer no authority on this one.
    ///
    /// # Errors
    ///
    /// Return the reason without calling `start` when authority is absent.
    fn operate(
        &self,
        command_path: &[String],
        operation: &Operation,
        start: &mut dyn FnMut(&OperationGrant),
    ) -> Result<(), BrokerFailure>;
}

/// Retains immutable artifact bytes. Dropping the value releases them.
///
/// The pin confers no authority to start a child or an operation.
pub trait RetainedArtifact {}

/// Run `spawn` for an admitted entrypoint under the authority's lease.
///
/// The returned child holds the artifact pin.
#[implements("FR-049-AC-13", "FR-064-AC-5")]
pub(super) fn launch(
    authority: &dyn RouteAuthority,
    route: &CommandRoute,
    entrypoint: &Path,
    spawn: impl FnOnce(&Path) -> Result<Supervised, ExecutionError>,
) -> Result<Supervised, ExecutionError> {
    let mut spawn = Some(spawn);
    let mut started = None;
    let retained = authority.launch(route, &mut |artifact| {
        if let Some(spawn) = spawn.take() {
            started = Some(if contains(artifact, entrypoint) {
                spawn(entrypoint)
            } else {
                Err(ExecutionError::Denied(BrokerFailure::ArtifactMismatch))
            });
        }
    });
    let started = started.transpose()?;
    match (retained, started) {
        (Ok(artifact), Some(started)) => Ok(started.retaining(artifact)),
        (Ok(_), None) => Err(ExecutionError::Denied(BrokerFailure::StateInvalid)),
        // Dropping a started child kills it.
        (Err(reason), _) => Err(ExecutionError::Denied(reason)),
    }
}

/// Pin the artifact of an admitted entrypoint after the authority's checks.
pub(super) fn pin(
    authority: &dyn RouteAuthority,
    route: &CommandRoute,
    entrypoint: &Path,
) -> Result<Box<dyn RetainedArtifact>, ExecutionError> {
    let mut contained = false;
    let artifact = authority
        .launch(route, &mut |artifact| {
            contained = contains(artifact, entrypoint);
        })
        .map_err(ExecutionError::Denied)?;
    if contained {
        Ok(artifact)
    } else {
        Err(ExecutionError::Denied(BrokerFailure::ArtifactMismatch))
    }
}

fn contains(artifact: &Path, entrypoint: &Path) -> bool {
    // Admission returned a canonical entrypoint.
    artifact
        .canonicalize()
        .is_ok_and(|artifact| entrypoint.starts_with(artifact))
}
