// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exact per-release tunnel exposure and the cloudflared connector (FR-121 through FR-129).
//!
//! Every operation works on one verified cluster instance. State under the selected IX root
//! records what an exposure added, so that later runs remove or replace exactly that. Charts and
//! public routing need admissions from an [`Authority`]. [`ProfileAuthority`] is the
//! distribution's authority and admits only what the operator's routing profile approves.

#![forbid(unsafe_code)]

mod authority;
mod connector;
mod controller;
mod error;
mod events;
mod host;
mod profile;
mod projection;
mod provider;
mod release;
mod settings;
mod state;
mod status;

pub use authority::{AdmittedChart, Authority, Route, RoutingAdmission};
pub use connector::{
    ChartOrigin, ConnectorChart, ConnectorOutcome, ConnectorRemoval, Credentials, DeferredCleanup,
};
pub use controller::{
    ExposeOutcome, Exposed, ReconcileRow, RowOutcome, Selector, StartReport, Tunnel,
    UnexposeOutcome,
};
pub use error::{Error, ErrorCode};
pub use events::{
    ConnectorState, ExposureLifecycleState, TunnelEvent, TunnelOperation, TunnelOutcome,
    TunnelReport,
};
pub use host::{DesiredHost, Hostname, TunnelDomain};
pub use profile::ProfileAuthority;
pub use projection::{Classification, Projection, RoutePart};
pub use release::{FailedRevision, InstalledRelease, LegacyScope, ReleaseKey};
pub use settings::{LegacyEntry, Settings};
pub use state::VERSION as STATE_VERSION;
pub use state::{SecretIdentity, StateStore};
pub use status::{
    ExposureState, ExposureStatus, ExposureUnknownReason, ObservedHost, PendingExposure,
    PendingKind, StatusReport, StatusSummary, TunnelStatus, Workload,
};
