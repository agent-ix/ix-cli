// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Typed lifecycle evidence for tunnel exposures and connector operations (FR-207).

use ix_cluster::ClusterIdentity;
use ix_lifecycle::{EventSink, Transition};
use serde::{Deserialize, Serialize};

use crate::{ErrorCode, ReleaseKey, TunnelStatus};

/// State of the tunnel connector on one cluster instance.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorState {
    /// No connector release or owned credential remains.
    Absent,
    /// This operation is applying or removing the connector.
    Applying,
    /// The connector deployment is ready.
    Ready,
    /// The release exists but is not ready.
    Degraded,
    /// Connector release removal completed while credential cleanup remains.
    CleanupPending,
    /// The connector state could not be established.
    Unknown,
}

/// State of one release's tunnel exposure lifecycle.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureLifecycleState {
    /// No IX exposure record exists.
    Unexposed,
    /// The exposure record was persisted before a release write.
    Applying,
    /// The recorded route has been confirmed.
    Active,
    /// An active record differs from the observed route.
    Drifted,
    /// Route removal was persisted and is not yet complete.
    Removing,
    /// Required exposure evidence could not be read.
    Unknown,
}

/// Kind of tunnel lifecycle operation in the final report.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelOperation {
    /// Apply or confirm an application route.
    Expose,
    /// Withdraw one application route.
    Unexpose,
    /// Read connector and exposure evidence.
    Status,
}

/// Outcome of a tunnel exposure mutation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelOutcome {
    /// A provider change was applied and confirmed.
    Applied,
    /// The requested route was already confirmed.
    Unchanged,
    /// The recorded route was withdrawn.
    Removed,
}

/// Shared report carried by the final event of a tunnel operation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelReport {
    /// Operation that produced this report.
    pub operation: TunnelOperation,
    /// Release whose exposure was selected, if any.
    pub release: Option<ReleaseKey>,
    /// Last evidenced lifecycle state for the selected release.
    pub exposure: Option<ExposureLifecycleState>,
    /// Validated host selected by expose, if any.
    pub host: Option<String>,
    /// Hosts selected by unexpose, if any.
    pub withdrawn_hosts: Vec<String>,
    /// Successful operation outcome, when applicable.
    pub outcome: Option<TunnelOutcome>,
    /// Read-only status report for status operations.
    pub status: Option<TunnelStatus>,
    /// Stable failure code for a failed operation.
    pub error: Option<String>,
}

/// One state change or completion from the tunnel lifecycle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TunnelEvent {
    /// A connector state change supported by observed evidence.
    Connector(Transition<ClusterIdentity, ConnectorState>),
    /// An exposure state change supported by durable and provider evidence.
    Exposure(Transition<ReleaseKey, ExposureLifecycleState>),
    /// A non-fatal tunnel condition.
    Warning(ErrorCode),
    /// The last event, containing the shared operation report.
    Finished(Box<TunnelReport>),
}

impl TunnelReport {
    pub(crate) const fn new(operation: TunnelOperation) -> Self {
        Self {
            operation,
            release: None,
            exposure: None,
            host: None,
            withdrawn_hosts: Vec::new(),
            outcome: None,
            status: None,
            error: None,
        }
    }
}

pub(crate) struct OperationEvents<'a> {
    sink: &'a mut dyn EventSink<TunnelEvent>,
    report: TunnelReport,
}

impl<'a> OperationEvents<'a> {
    pub(crate) fn new(
        operation: TunnelOperation,
        sink: &'a mut dyn EventSink<TunnelEvent>,
    ) -> Self {
        Self {
            sink,
            report: TunnelReport::new(operation),
        }
    }

    pub(crate) fn exposure(
        &mut self,
        release: &ReleaseKey,
        from: ExposureLifecycleState,
        to: ExposureLifecycleState,
    ) {
        if from == to {
            return;
        }
        self.report.release = Some(release.clone());
        self.report.exposure = Some(to);
        self.sink.emit(TunnelEvent::Exposure(Transition::new(
            release.clone(),
            from,
            to,
        )));
    }

    pub(crate) fn observed(&mut self, release: &ReleaseKey, state: ExposureLifecycleState) {
        self.report.release = Some(release.clone());
        self.report.exposure = Some(state);
    }

    pub(crate) const fn exposure_state(&self) -> Option<ExposureLifecycleState> {
        self.report.exposure
    }

    pub(crate) fn finish(mut self, error: Option<ErrorCode>) {
        self.report.error = error.map(|code| code.as_str().to_owned());
        self.sink.emit(TunnelEvent::Finished(Box::new(self.report)));
    }

    pub(crate) fn report_mut(&mut self) -> &mut TunnelReport {
        &mut self.report
    }
}
