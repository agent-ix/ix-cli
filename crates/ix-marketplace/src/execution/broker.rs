// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Mediated operations started for a structured child.

use ix_module::protocol::{
    BrokerDenial, BrokerFailure, BrokerReply, BrokerRequest, BrokerResult, JsonObject, JsonPayload,
    MAX_FRAME_BYTES, Operation,
};
use ix_trace_rs::implements;

use super::authority::RouteAuthority;
use super::registry::ModuleRegistry;

/// Room for the reply's envelope, which carries bounded identifiers.
const MAX_REPLY_BYTES: usize = MAX_FRAME_BYTES - 512;

/// One current grant, read by the authority from its own records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationGrant {
    /// Operation and schema version that the grant permits.
    pub operation: Operation,
    /// Approved service audience.
    pub audience: String,
    /// Qualified identifier of the credential, when the operation uses one.
    pub secret: Option<String>,
}

/// The remainder of a started operation. It may outlive the child that asked, but
/// ends with the host process.
pub type OperationCompletion = Box<dyn FnOnce() -> Result<JsonObject, BrokerFailure> + Send>;

/// Host-registered implementation of one versioned operation.
pub trait OperationProvider {
    /// Return the operation and schema version implemented here.
    fn operation(&self) -> &Operation;

    /// Return the only service audience this provider contacts.
    fn audience(&self) -> &str;

    /// Decode the parameters into the operation's closed type.
    ///
    /// This runs under the authority's lease and performs no credential lookup or
    /// other I/O.
    ///
    /// # Errors
    ///
    /// Return [`BrokerFailure::InvalidParameters`] for a rejected object.
    fn prepare(
        &self,
        parameters: &JsonObject,
    ) -> Result<Box<dyn PreparedOperation + '_>, BrokerFailure>;
}

/// An operation with validated parameters.
pub trait PreparedOperation {
    /// Resolve the granted credential and initiate the operation.
    ///
    /// This runs under the authority's lease. Leave waiting for the service to the
    /// returned completion, which yields only the declared result fields.
    ///
    /// # Errors
    ///
    /// Return a sanitized reason if the operation did not start.
    fn start(self: Box<Self>, grant: &OperationGrant)
    -> Result<OperationCompletion, BrokerFailure>;
}

/// Authorize and start one request from a child that is still running.
#[implements("FR-047-AC-9", "FR-049-AC-14", "FR-052-AC-6", "FR-064-AC-6")]
pub(super) fn start(
    registry: &ModuleRegistry<'_>,
    authority: &dyn RouteAuthority,
    command_path: &[String],
    request: &BrokerRequest,
) -> Result<OperationCompletion, BrokerFailure> {
    let mut started = None;
    authority.operate(command_path, &request.operation, &mut |grant| {
        if started.is_none() {
            started = Some(dispatch(registry, request, grant));
        }
    })?;
    started.unwrap_or(Err(BrokerFailure::StateInvalid))
}

fn dispatch(
    registry: &ModuleRegistry<'_>,
    request: &BrokerRequest,
    grant: &OperationGrant,
) -> Result<OperationCompletion, BrokerFailure> {
    if grant.operation != request.operation {
        return Err(BrokerFailure::CapabilityDenied);
    }
    let provider = registry
        .operation(&request.operation)
        .ok_or(BrokerFailure::ProviderUnavailable)?;
    if provider.audience() != grant.audience {
        return Err(BrokerFailure::CapabilityDenied);
    }
    provider.prepare(&request.parameters)?.start(grant)
}

/// Build the reply, refusing a projection that cannot fit in one frame.
pub(super) fn reply(result: Result<JsonObject, BrokerFailure>) -> BrokerReply {
    let reply = match result {
        Ok(result) => BrokerReply::Ok(BrokerResult { result }),
        Err(code) => return denial(code),
    };
    match JsonPayload::try_encode(&reply) {
        Ok(encoded) if encoded.as_str().len() <= MAX_REPLY_BYTES => reply,
        _ => denial(BrokerFailure::OperationFailed),
    }
}

fn denial(code: BrokerFailure) -> BrokerReply {
    BrokerReply::Error(BrokerDenial { code })
}
