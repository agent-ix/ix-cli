// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! JSON stdout and process outcome follow the host event payload.

use std::process::ExitCode;

use ix_cli_kit::Outcome;
use ix_lifecycle::EventSink;
use ix_marketplace::lifecycle::{
    CommitPhase, GenerationId, LifecycleCode, LifecycleError, ModuleLifecycleEvent, ModuleReport,
    Publication,
};
use ix_trace_rs::trace;

use super::{listed_report, published_report};
use crate::diagnostics::HostError;
use crate::events::AppEvents;

fn report_json(events: &AppEvents) -> Vec<u8> {
    let report = events
        .module_report()
        .expect("the operation emitted a terminal report");
    let mut json = ix_cli_kit::json::encode_canonical(&report, false)
        .unwrap()
        .into_bytes();
    json.push(b'\n');
    json
}

fn failed_payload_code(events: &AppEvents) -> LifecycleCode {
    match events.module_report() {
        Some(ModuleReport::Failed { code, .. }) => *code,
        _ => panic!("the operation did not emit a failed terminal report"),
    }
}

fn host_lifecycle_code(error: &HostError) -> LifecycleCode {
    match error {
        HostError::Lifecycle(error) => error.code(),
        _ => panic!("the host did not preserve the lifecycle error"),
    }
}

#[trace("FR-207-AC-5")]
#[test]
fn listed_json_stdout_and_success_status_follow_the_finished_event() {
    let mut events = AppEvents::default();
    events.emit(ModuleLifecycleEvent::Finished(ModuleReport::Listed(
        Vec::new(),
    )));
    let mut stdout = Vec::new();

    let status = listed_report(&events, Ok(Vec::new()), true, &mut stdout).unwrap();

    assert_eq!(status, ExitCode::SUCCESS);
    assert_eq!(stdout, report_json(&events));
}

#[trace("FR-207-AC-5")]
#[test]
fn refused_json_stdout_and_status_follow_the_finished_event() {
    let mut events = AppEvents::default();
    events.emit(ModuleLifecycleEvent::Finished(ModuleReport::Failed {
        code: LifecycleCode::TrustDenied,
        committed: None,
    }));
    let mut stdout = Vec::new();

    let error = published_report(
        &events,
        Err(LifecycleError::new(LifecycleCode::TrustDenied, "denied")),
        true,
        &mut stdout,
    )
    .expect_err("a refusal must retain its terminal status");

    assert_eq!(host_lifecycle_code(&error), failed_payload_code(&events));
    assert_eq!(error.exit_code(), Outcome::Refused.into());
    assert_eq!(stdout, report_json(&events));
}

#[trace("FR-207-AC-5")]
#[test]
fn committed_failure_json_stdout_and_status_follow_the_finished_event() {
    let committed = Publication {
        generation: GenerationId::default(),
        phase: CommitPhase::Removed,
        receipts: Vec::new(),
    };
    let mut events = AppEvents::default();
    events.emit(ModuleLifecycleEvent::Finished(ModuleReport::Failed {
        code: LifecycleCode::RetirementUnconfirmed,
        committed: Some(committed),
    }));
    let mut stdout = Vec::new();

    let error = published_report(
        &events,
        Err(LifecycleError::new(
            LifecycleCode::RetirementUnconfirmed,
            "retirement was not confirmed",
        )),
        true,
        &mut stdout,
    )
    .expect_err("a committed retirement failure must retain its terminal status");

    assert_eq!(host_lifecycle_code(&error), failed_payload_code(&events));
    assert_eq!(error.exit_code(), Outcome::Internal.into());
    assert_eq!(stdout, report_json(&events));
    assert!(
        std::str::from_utf8(&stdout)
            .expect("JSON is UTF-8")
            .contains("\"committed\"")
    );
}
