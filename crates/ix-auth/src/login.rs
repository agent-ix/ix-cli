// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! One login from discovery to the stored session.

use std::io;

use ix_secrets::Keyring;
use ix_trace_rs::implements;
use jiff::Timestamp;

use crate::device::{Approval, Service};
use crate::error::AuthError;
use crate::host::Endpoint;
use crate::session::{Metadata, Sessions, TokenMetadata};
use crate::transport::{Clock, Transport};

/// Logs in to `endpoint` and returns the stored expiry.
///
/// `present` shows the approval page before the first poll.
#[implements("FR-171-AC-1", "FR-171-AC-2", "FR-171-AC-7")]
pub(crate) fn login(
    endpoint: &Endpoint,
    sessions: &Sessions<impl Metadata, impl Keyring>,
    transport: &impl Transport,
    clock: &impl Clock,
    present: impl FnOnce(&Approval) -> io::Result<()>,
) -> Result<Timestamp, AuthError> {
    let host = endpoint.host();
    sessions.preflight(host)?;
    let service = Service::discover(endpoint, transport)?;
    let authorization = service.authorize(transport, clock)?;
    present(&authorization.approval)?;
    let tokens = service.poll(&authorization, transport, clock)?;
    let expiry = clock
        .now()
        .saturating_add(tokens.lifetime.unwrap_or_default())
        .unwrap_or(Timestamp::MAX);
    let scope = tokens.scope.clone().unwrap_or(service.scope);
    let record = TokenMetadata::complete(host, service.audience, scope, expiry);
    sessions.save(host, &tokens, &record)?;
    Ok(expiry)
}
