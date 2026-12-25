// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Contract tests for a standalone telemetry consumer.

#![allow(clippy::expect_used)]

use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use ix_cli_kit::Outcome;
use ix_telemetry::{
    Consent, DurationBucket, ExportError, Exporter, Measurement, Operation, OperationEvent,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

#[derive(Default)]
struct Recording(RefCell<Vec<Value>>);

impl Exporter for Recording {
    fn export(&self, event: &OperationEvent) -> Result<(), ExportError> {
        self.0
            .borrow_mut()
            .push(serde_json::to_value(event).expect("serialize event"));
        Ok(())
    }
}

fn verify_fixture(run_id: &str, workflow: &Path) -> Outcome {
    assert_eq!(run_id, "sentinel-run-id");
    assert_eq!(workflow, Path::new("sentinel-workflow-definition"));
    Outcome::Refused
}

#[test]
#[trace("FR-088-AC-3", "FR-088-AC-4")]
fn standalone_flow_verify_uses_the_public_consent_and_event_types() {
    let recording = Recording::default();
    for (before, after) in [
        (Consent::Disabled, Consent::Enabled),
        (Consent::Enabled, Consent::Disabled),
        (Consent::Enabled, Consent::Enabled),
    ] {
        let measurement = Measurement::start(Operation::FlowVerify, before);
        let outcome = verify_fixture("sentinel-run-id", Path::new("sentinel-workflow-definition"));
        if let Some(event) = measurement.and_then(|timer| timer.finish(outcome).admit(after)) {
            assert_eq!(event.operation(), Operation::FlowVerify);
            assert_eq!(event.outcome(), Outcome::Refused);
            assert!(!format!("{event:?}").contains("sentinel"));
            let bucket = serde_json::to_value(event.duration_bucket()).expect("approved bucket");
            recording.export(&event).expect("record event");
            assert_eq!(
                recording.0.borrow().as_slice(),
                &[json!({
                    "operation": "flow_verify", "outcome": "refused", "duration_bucket": bucket,
                })]
            );
        } else {
            assert!(recording.0.borrow().is_empty());
        }
    }
    assert_eq!(recording.0.borrow().len(), 1);
}

#[test]
#[trace("FR-088-AC-2")]
fn bucket_boundaries_use_monotonic_elapsed_time() {
    for (nanos, bucket) in [
        (0, DurationBucket::Under10Millis),
        (9_999_999, DurationBucket::Under10Millis),
        (10_000_000, DurationBucket::Under100Millis),
        (99_999_999, DurationBucket::Under100Millis),
        (100_000_000, DurationBucket::UnderOneSecond),
        (999_999_999, DurationBucket::UnderOneSecond),
        (1_000_000_000, DurationBucket::UnderTenSeconds),
        (9_999_999_999, DurationBucket::UnderTenSeconds),
        (10_000_000_000, DurationBucket::TenSecondsOrMore),
    ] {
        assert_eq!(DurationBucket::from(Duration::from_nanos(nanos)), bucket);
    }
    assert_eq!(
        DurationBucket::from(Duration::MAX),
        DurationBucket::TenSecondsOrMore
    );
}
