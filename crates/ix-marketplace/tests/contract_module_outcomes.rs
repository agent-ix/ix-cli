// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Module effects after selection, refusal and reopening, through the real scope store.

#![cfg(unix)]
#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(
    dead_code,
    reason = "only the linked admission path is enabled in the rollback window"
)]
mod fixture;

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;

use fixture::{Fault, Fixture, Manifest, Package, files};
use ix_marketplace::ArtifactIdentity;
use ix_marketplace::lifecycle::{
    Admission, AdmissionContext, Admitted, ArtifactAccess, ArtifactLimits, CommitPhase,
    FailurePoint, Installer, LifecycleCode, LifecycleControl, LifecycleError,
    ModuleLifecycleEvent as Event, ModulePhase, ModuleReport, Publication, ReceiptAction,
    ReceiptId, ScopePhase, Uninterrupted,
};
use ix_trace_rs::trace;
use serde_json::json;

const PRIVATE_PATH: &str = "operator-credential-canary";
const RAW_REPLY: &str = "private-provider-response-canary";

/// Preserve the provider request separately from what a reporter is allowed to learn.
struct AdmissionLog<'a> {
    site: &'a Fixture,
    requests: Mutex<Vec<ArtifactIdentity>>,
    refuse: bool,
}

impl Admission for AdmissionLog<'_> {
    type Manifest = Manifest;

    fn admit(
        &self,
        context: AdmissionContext<'_>,
        id: &ArtifactIdentity,
        sealed: &Path,
    ) -> Result<Admitted<Manifest>, LifecycleError> {
        self.requests.lock().unwrap().push(id.clone());
        if self.refuse {
            return Err(LifecycleError::new(
                LifecycleCode::IncompatibleCandidate,
                RAW_REPLY,
            ));
        }
        self.site.admission.admit(context, id, sealed)
    }
}

fn publish(
    site: &Fixture,
    adapter: &AdmissionLog<'_>,
    control: &dyn LifecycleControl,
    sink: &mut impl FnMut(Event),
) -> Result<Publication, LifecycleError> {
    let installer = Installer::new(
        site.catalog.scope.clone(),
        &site.catalog,
        &site.trust,
        Some(adapter),
        &site.reservations,
        ArtifactLimits::default(),
    )?;
    let path = site.link_dir(PRIVATE_PATH);
    fs::write(path.join("payload.txt"), RAW_REPLY).unwrap();
    let link = installer.capture_link(&path, &Uninterrupted)?;
    let plan = installer.plan(
        site.lock(&[&Package::linked(link.digest())]),
        true,
        Some(&link),
    )?;
    let approval = plan.authorize(|_| true)?;
    installer.observed(sink).install(
        &plan,
        &approval,
        Some(link),
        ArtifactAccess::Offline,
        control,
    )
}

#[test]
#[trace("FR-207-AC-2", "FR-207-AC-3", "FR-207-AC-4", "FR-207-AC-5")]
fn a_closed_consumer_cannot_change_requests_or_disclose_a_provider_refusal() {
    for refuse in [true, false] {
        let mut runs = Vec::new();
        for closed in [false, true] {
            let site = Fixture::new();
            let adapter = AdmissionLog {
                site: &site,
                requests: Mutex::default(),
                refuse,
            };
            let (reader, mut writer) = io::pipe().unwrap();
            // A closed pipe has no reader. Socket half-close can still accept
            // buffered writes on macOS.
            let _reader = (!closed).then_some(reader);
            let mut events = Vec::new();
            let outcome = publish(&site, &adapter, &Uninterrupted, &mut |event| {
                let write = writer.write_all(b"effect");
                if closed {
                    assert_eq!(write.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
                } else {
                    write.unwrap();
                }
                events.push(event);
            });
            let Some((Event::Finished(report), prior)) = events.split_last() else {
                panic!("{events:?}")
            };
            assert!(
                !prior
                    .iter()
                    .any(|event| matches!(event, Event::Finished(_)))
            );
            let wire = serde_json::to_value(report).unwrap();
            for marker in [PRIVATE_PATH, RAW_REPLY] {
                assert!(!format!("{events:?}").contains(marker));
                assert!(!wire.to_string().contains(marker));
            }
            if refuse {
                let error = outcome.unwrap_err();
                assert_eq!(error.code(), LifecycleCode::IncompatibleCandidate);
                assert!(error.to_string().contains(RAW_REPLY));
                assert_eq!(wire, json!({"code":error.code()}));
                assert!(
                    matches!(prior, [Event::Module(change)] if change.to == ModulePhase::Discovered)
                );
                assert!(site.installer().list().unwrap().is_empty());
            } else {
                let result = outcome.unwrap();
                assert_eq!(result.phase, CommitPhase::Active);
                assert_eq!(wire, serde_json::to_value(&result).unwrap());
                assert_eq!(
                    site.installer().list().unwrap()[0].receipt,
                    result.receipts[0]
                );
            }
            let requests = adapter.requests.into_inner().unwrap();
            assert_eq!(requests.len(), 1);
            let phase = match report {
                ModuleReport::Published(value) => Ok(value.phase),
                ModuleReport::Failed { code, .. } => Err(*code),
                ModuleReport::Installed(_) => panic!("link returned a catalog install report"),
                ModuleReport::Listed(_) => panic!("install returned a listing"),
            };
            runs.push((requests, phase, events.len()));
        }
        assert_eq!(runs[0], runs[1]);
    }
}

fn installed(site: &Fixture) -> ReceiptId {
    let adapter = AdmissionLog {
        site,
        requests: Mutex::default(),
        refuse: false,
    };
    let result = publish(site, &adapter, &Uninterrupted, &mut |_| {}).unwrap();
    *result.receipts.first().unwrap()
}

#[test]
#[trace("FR-207-AC-1", "FR-207-AC-5", "FR-062-AC-6")]
fn uninstall_names_the_removed_receipt_exactly_once_and_retry_is_inert() {
    let site = Fixture::new();
    let id = installed(&site);
    let installer = site.installer();
    let plan = installer
        .receipt_plan(ReceiptAction::Uninstall, &[id])
        .unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let mut events = Vec::new();
    let result = installer
        .observed(&mut |event| events.push(event))
        .uninstall(&plan, &approval, &Uninterrupted)
        .unwrap();
    let [
        Event::Scope(start),
        Event::Scope(done),
        Event::Module(removal),
        Event::Finished(report),
    ] = events.as_slice()
    else {
        panic!("{events:?}")
    };
    assert_eq!(start.to, ScopePhase::Publishing(result.generation));
    assert_eq!(done.from, start.to);
    assert_eq!(done.to, ScopePhase::Settled(result.generation));
    assert_eq!(done.subject, start.subject);
    assert_eq!(removal.subject.receipt, Some(id));
    assert_eq!(
        (removal.from, removal.to),
        (ModulePhase::Active, ModulePhase::Removed)
    );
    assert_eq!(result.phase, CommitPhase::Removed);
    assert_eq!(result.receipts, [id]);
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        serde_json::to_value(&result).unwrap()
    );

    let fresh = site.installer();
    let plan = fresh.receipt_plan(ReceiptAction::Uninstall, &[id]).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let before = files(&site.root);
    events.clear();
    let retry = fresh
        .observed(&mut |event| events.push(event))
        .uninstall(&plan, &approval, &Uninterrupted)
        .unwrap();
    assert_eq!(retry.phase, CommitPhase::Unchanged);
    assert_eq!(retry.generation, result.generation);
    assert_eq!(retry.receipts, [] as [ReceiptId; 0]);
    assert!(
        matches!(events.as_slice(), [Event::Finished(ModuleReport::Published(report))] if report.phase == CommitPhase::Unchanged)
    );
    assert_eq!(files(&site.root), before);
}

#[test]
#[trace("FR-207-AC-2", "FR-207-AC-5")]
fn a_failed_uninstall_reports_only_durable_removal_and_an_uncertain_read_is_terminal() {
    for stop in [
        FailurePoint::Prepared,
        FailurePoint::ReferenceSync,
        FailurePoint::RetireRemove,
        FailurePoint::RetireSync,
    ] {
        let site = Fixture::new();
        let id = installed(&site);
        let installer = site.installer();
        let plan = installer
            .receipt_plan(ReceiptAction::Uninstall, &[id])
            .unwrap();
        let approval = plan.authorize(|_| true).unwrap();
        let mut events = Vec::new();
        let error = installer
            .observed(&mut |event| events.push(event))
            .uninstall(&plan, &approval, &Fault(stop))
            .unwrap_err();
        let Some((Event::Finished(report), prior)) = events.split_last() else {
            panic!("{events:?}")
        };
        let durable = matches!(stop, FailurePoint::RetireRemove | FailurePoint::RetireSync);
        assert_eq!(prior.iter().filter(|event| matches!(event, Event::Module(change) if change.to == ModulePhase::Removed && change.subject.receipt == Some(id))).count(), usize::from(durable));
        assert!(
            !prior
                .iter()
                .any(|event| matches!(event, Event::Finished(_)))
        );
        let mut expected = json!({"code":error.code()});
        if durable {
            let last = error.committed().unwrap();
            assert_eq!(last.phase, CommitPhase::Removed);
            assert_eq!(last.receipts, [id]);
            expected["committed"] = serde_json::to_value(last).unwrap();
        }
        assert_eq!(serde_json::to_value(report).unwrap(), expected);
        events.clear();
        let reopened = site.installer();
        let listed = reopened.observed(&mut |event| events.push(event)).list();
        let [Event::Finished(status)] = events.as_slice() else {
            panic!("{events:?}")
        };
        match stop {
            FailurePoint::ReferenceSync | FailurePoint::RetireRemove => {
                let code = listed.unwrap_err().code();
                assert_eq!(code, LifecycleCode::PublicationUncertain);
                assert_eq!(serde_json::to_value(status).unwrap(), json!({"code":code}));
            }
            FailurePoint::Prepared => {
                assert_eq!(listed.unwrap()[0].receipt, id);
            }
            FailurePoint::RetireSync => assert!(listed.unwrap().is_empty()),
            _ => unreachable!(),
        }
    }
}
