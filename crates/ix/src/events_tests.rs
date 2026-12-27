// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host readers consume the typed wrapped stream and its terminal result.

use ix_deploy::{DeployCompletion, DeployEvent, HaltOutcome};
use ix_lifecycle::EventSink;
use ix_marketplace::lifecycle::{ModuleLifecycleEvent, ModuleReport};
use ix_trace_rs::trace;

use super::{AppEvent, AppEvents};
use crate::identity::{IdentityCompletion, IdentityEvent};

#[trace("FR-207-AC-5")]
#[test]
fn wrapped_finished_report_is_the_only_list_result_read_by_the_host() {
    let mut events = AppEvents::default();
    events.emit(ModuleLifecycleEvent::Finished(ModuleReport::Listed(
        Vec::new(),
    )));

    assert!(matches!(
        events.as_slice(),
        [AppEvent::Module(ModuleLifecycleEvent::Finished(ModuleReport::Listed(rows)))]
            if rows.is_empty()
    ));
    let report = events.module_report();
    assert!(matches!(report, Some(ModuleReport::Listed(rows)) if rows.is_empty()));
    assert_eq!(serde_json::to_value(report).unwrap(), serde_json::json!([]));
}

#[trace("FR-207-AC-1", "FR-207-AC-2", "FR-207-AC-3")]
#[test]
fn host_reads_each_wrapped_domain_terminal_result() {
    let identity = IdentityCompletion::default();
    let deployment = DeployCompletion::Remove(Ok(HaltOutcome::Absent));
    let mut events = AppEvents::default();
    events.emit(IdentityEvent::Finished(identity));
    events.emit(DeployEvent::Finished(deployment));

    assert!(events.identity_completion().is_some());
    assert!(matches!(
        events.deployment_completion(),
        Some(DeployCompletion::Remove(Ok(HaltOutcome::Absent)))
    ));
}
