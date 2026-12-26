// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Consent-bound observations for IX command-line applications (FR-087–FR-089).

#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_module::protocol::TerminalReport;
use ix_trace_rs::implements;
use serde::{Serialize, Serializer};

/// The reviewed catalog of operations that can produce observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// Read or change a configuration setting.
    Config,
    /// Manage a credential.
    Secrets,
    /// Manage catalog registrations.
    MarketplaceSources,
    /// Search catalog metadata.
    MarketplaceSearch,
    /// Refresh a catalog snapshot.
    MarketplaceRefresh,
    /// Generate a catalog index.
    MarketplaceIndex,
    /// Check for or install an update.
    Update,
    /// Check the environment.
    Doctor,
    /// List or create from element taps.
    Elements,
    /// Create, check, test or package a module.
    ModuleAuthoring,
    /// List, install, repair or remove modules.
    ModuleLifecycle,
    /// List, grant or revoke module authority.
    ModuleAuthority,
    /// Run a command of an installed module.
    ModuleCommand,
    /// Bootstrap, deploy, halt or list local services.
    LocalDeployment,
    /// Manage the local cluster.
    LocalCluster,
    /// Run a command in a throwaway cluster, or delete clusters that such a run left.
    LocalEphemeral,
    /// Manage local identity.
    LocalIdentity,
    /// Manage tunnel exposure.
    Tunnel,
    /// Verify a standalone workflow run.
    FlowVerify,
}

/// A coarse monotonic elapsed-time range.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum DurationBucket {
    /// Less than 10 milliseconds.
    #[serde(rename = "under_10ms")]
    Under10Millis,
    /// At least 10 milliseconds and less than 100 milliseconds.
    #[serde(rename = "10_to_99ms")]
    Under100Millis,
    /// At least 100 milliseconds and less than one second.
    #[serde(rename = "100_to_999ms")]
    UnderOneSecond,
    /// At least one second and less than 10 seconds.
    #[serde(rename = "1_to_9s")]
    UnderTenSeconds,
    /// At least 10 seconds.
    #[serde(rename = "10s_or_more")]
    TenSecondsOrMore,
}

impl From<Duration> for DurationBucket {
    #[implements("FR-088-AC-2")]
    fn from(elapsed: Duration) -> Self {
        match elapsed.as_millis() {
            0..=9 => Self::Under10Millis,
            10..=99 => Self::Under100Millis,
            100..=999 => Self::UnderOneSecond,
            1_000..=9_999 => Self::UnderTenSeconds,
            _ => Self::TenSecondsOrMore,
        }
    }
}

/// One allowlisted observation admitted for export.
#[derive(Debug, Eq, PartialEq, Serialize)]
#[implements("FR-088-AC-3", "FR-090-AC-1", "FR-090-AC-2")]
pub struct OperationEvent {
    operation: Operation,
    duration_bucket: DurationBucket,
    #[serde(serialize_with = "serialize_outcome")]
    outcome: Outcome,
}

impl OperationEvent {
    /// Returns the registered operation identifier.
    #[must_use]
    pub const fn operation(&self) -> Operation {
        self.operation
    }

    /// Returns the coarse elapsed-time range.
    #[must_use]
    pub const fn duration_bucket(&self) -> DurationBucket {
        self.duration_bucket
    }

    /// Returns the final command outcome.
    #[must_use]
    pub const fn outcome(&self) -> Outcome {
        self.outcome
    }
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde field serializers receive references"
)]
fn serialize_outcome<S: Serializer>(outcome: &Outcome, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(outcome.as_str())
}

/// The outcome that an `ix-module` terminal report states.
///
/// Only the status is read, so a payload or message cannot reach an event.
#[must_use]
#[implements("FR-088-AC-6")]
pub const fn report_outcome(report: &TerminalReport) -> Outcome {
    match report {
        TerminalReport::Ok { .. } => Outcome::Ok,
        TerminalReport::Partial { .. } => Outcome::Partial,
        TerminalReport::Refused { .. } => Outcome::Refused,
        TerminalReport::Invalid { .. } => Outcome::Invalid,
        TerminalReport::Internal { .. } => Outcome::Internal,
    }
}

/// A decision made by the caller's trusted consent policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Consent {
    /// The caller has established no current authority.
    #[default]
    Disabled,
    /// The caller has established explicit current authority.
    Enabled,
}

/// An eligible operation's monotonic measurement.
pub struct Measurement {
    operation: Operation,
    started: Instant,
}

impl Measurement {
    /// Starts measuring an operation only when the caller has established consent.
    #[must_use]
    #[implements("FR-087-AC-1", "FR-088-AC-4")]
    pub fn start(operation: Operation, consent: Consent) -> Option<Self> {
        (consent == Consent::Enabled).then(|| Self {
            operation,
            started: Instant::now(),
        })
    }

    /// Captures the outcome of the report that an SDK module is about to send.
    #[must_use]
    #[implements("FR-088-AC-6")]
    pub fn report(self, report: &TerminalReport) -> Observation {
        self.finish(report_outcome(report))
    }

    /// Captures the final outcome before the caller rechecks consent.
    #[must_use]
    pub fn finish(self, outcome: Outcome) -> Observation {
        Observation {
            operation: self.operation,
            duration_bucket: self.started.elapsed().into(),
            outcome,
        }
    }
}

/// A completed observation awaiting a fresh consent decision.
pub struct Observation {
    operation: Operation,
    duration_bucket: DurationBucket,
    outcome: Outcome,
}

impl Observation {
    /// Admits the observation for a single export attempt if consent is current.
    #[must_use]
    #[implements("FR-089-AC-1", "FR-088-AC-4")]
    pub fn admit(self, consent: Consent) -> Option<OperationEvent> {
        if consent == Consent::Disabled {
            return None;
        }
        Some(OperationEvent {
            operation: self.operation,
            duration_bucket: self.duration_bucket,
            outcome: self.outcome,
        })
    }
}

/// A best-effort destination for allowlisted events.
pub trait Exporter {
    /// Attempts one delivery. The caller owns deadlines and lifecycle.
    ///
    /// # Errors
    /// Returns a typed disposition. Implementations perform one bounded attempt
    /// and must not print diagnostics, retry, or leave independent work running.
    fn export(&self, event: &OperationEvent) -> Result<(), ExportError>;
}

/// An export failure with no caller or destination data.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExportError {
    /// The destination could not be verified or initialized.
    #[error("telemetry destination unavailable")]
    Unavailable,
    /// Another event holds destination write authority.
    #[error("telemetry destination busy")]
    Busy,
    /// The delivery window expired.
    #[error("telemetry delivery expired")]
    Expired,
    /// The event could not be published.
    #[error("telemetry publication failed")]
    WriteFailed,
}
