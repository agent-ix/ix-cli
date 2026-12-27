// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host readers consume the typed wrapped stream and its terminal result.

use ix_cluster::{ClusterCompletion, ClusterEvent, ErrorCode, PowerCompletion};
use ix_deploy::{DeployCompletion, DeployEvent, HaltOutcome};
use ix_lifecycle::EventSink;
use ix_marketplace::lifecycle::{ModuleLifecycleEvent, ModuleReport};
use ix_secrets::{SecretEvent, SecretReport};
use ix_trace_rs::trace;
use ix_tunnel::{TunnelEvent, TunnelOperation, TunnelReport};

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

#[trace("FR-207-AC-1", "FR-207-AC-2", "FR-207-AC-3", "FR-207-AC-4")]
#[test]
fn host_reads_each_wrapped_domain_terminal_result() {
    let identity = IdentityCompletion::default();
    let deployment = DeployCompletion::Remove(Ok(HaltOutcome::Absent));
    let cluster = ClusterCompletion::Power(PowerCompletion {
        nodes: Vec::new(),
        api_ready: None,
        code: Some(ErrorCode::Failed),
    });
    let tunnel = TunnelReport {
        operation: TunnelOperation::Status,
        release: None,
        exposure: None,
        host: None,
        withdrawn_hosts: Vec::new(),
        outcome: None,
        status: None,
        error: Some("failed".to_owned()),
    };
    let secret = SecretReport::default();

    let mut events = AppEvents::default();
    events.emit(IdentityEvent::Finished(identity));
    events.emit(DeployEvent::Finished(deployment));
    events.emit(ClusterEvent::Finished(cluster));
    events.emit(TunnelEvent::Finished(Box::new(tunnel)));
    events.emit(SecretEvent::Finished(secret));

    assert!(events.identity_completion().is_some());
    assert!(matches!(
        events.deployment_completion(),
        Some(DeployCompletion::Remove(Ok(HaltOutcome::Absent)))
    ));
    assert!(matches!(
        events.cluster_completion(),
        Some(ClusterCompletion::Power(report)) if report.nodes.is_empty()
                && report.api_ready.is_none()
                && report.code == Some(ErrorCode::Failed)
    ));
    assert!(matches!(
        events.tunnel_report(),
        Some(report) if report.operation == TunnelOperation::Status
                && report.error.as_deref() == Some("failed")
    ));
    assert!(matches!(
        events.secret_report(),
        Some(report) if report == &SecretReport::default()
    ));
}
