// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host presentation keeps retained receipt state separate from current eligibility.

use ix_lifecycle::EventSink;
use ix_marketplace::lifecycle::{LifecycleError, ModuleLifecycleEvent, ModuleReport};
use ix_trace_rs::trace;

use super::{HistoryReason, LifecycleCode, ReceiptState, listed_report, listing_status};
use crate::events::AppEvents;

#[trace("FR-208-AC-4")]
#[test]
fn unknown_history_is_rendered_as_unknown_with_its_reason() {
    let status = listing_status(
        ReceiptState::Unknown,
        Some(HistoryReason::HistoryUnrecorded),
        None,
        None,
    );

    assert_eq!(
        status,
        "receipt=unknown history=history_unrecorded activation=none eligibility=not_applicable"
    );
}

#[trace("FR-208-AC-3")]
#[test]
fn active_receipt_remains_active_when_current_execution_is_blocked() {
    let status = listing_status(
        ReceiptState::Active,
        None,
        Some("scope-7-2"),
        Some(LifecycleCode::TrustDenied),
    );

    assert_eq!(
        status,
        "receipt=active history=none activation=scope-7-2 eligibility=blocked(trust_denied)"
    );
}

#[trace("FR-208-AC-1")]
#[test]
fn superseded_receipt_is_not_presented_as_inactive_or_selected() {
    let status = listing_status(ReceiptState::Superseded, None, None, None);

    assert_eq!(
        status,
        "receipt=superseded history=none activation=none eligibility=not_applicable"
    );
}

#[trace("FR-207-AC-5")]
#[test]
fn json_stdout_is_the_exact_finished_report_for_success_and_failure()
-> Result<(), Box<dyn std::error::Error>> {
    let mut success_events = AppEvents::default();
    success_events.emit(ModuleLifecycleEvent::Finished(ModuleReport::Listed(
        Vec::new(),
    )));
    let success_report = success_events.module_report();
    let success_json = ix_cli_kit::json::encode_canonical(&success_report, false)?;
    let mut success_stdout = Vec::new();
    let success = listed_report(&success_events, Ok(Vec::new()), true, &mut success_stdout);
    assert!(success.is_ok());
    assert_eq!(success_stdout, format!("{success_json}\n").as_bytes());

    let error = LifecycleError::new(LifecycleCode::TrustDenied, "denied");
    let mut failed_events = AppEvents::default();
    failed_events.emit(ModuleLifecycleEvent::Finished(ModuleReport::Failed {
        code: LifecycleCode::TrustDenied,
        committed: None,
    }));
    let failed_report = failed_events.module_report();
    let failed_json = ix_cli_kit::json::encode_canonical(&failed_report, false)?;
    let mut failed_stdout = Vec::new();
    let failed = listed_report(&failed_events, Err(error), true, &mut failed_stdout);
    assert!(failed.is_err());
    assert_eq!(failed_stdout, format!("{failed_json}\n").as_bytes());
    Ok(())
}
