// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Publication evidence from real private linked receipts.

#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(dead_code, reason = "only the linked provider is exercised here")]
mod fixture;

use std::io::{self, Write};

use fixture::{Fixture, Manifest, Package};
use ix_marketplace::lifecycle::{
    ArtifactAccess, CommitPhase, FailurePoint, InstallReport, LifecycleCode, LifecycleControl,
    LifecycleError, ModuleLifecycleEvent as Event, ModulePhase, ModuleReport, Publication,
    ScopePhase, Uninterrupted,
};
use ix_trace_rs::trace;
use serde_json::json;

#[test]
#[trace("FR-202-AC-1", "FR-207-AC-5", "FR-060-AC-7")]
fn install_report_keeps_plan_provenance_and_window_still_refuses_catalog_writes() {
    let fixture = Fixture::new();
    let package = fixture.publish("tool", "1.0.0", Manifest::command("tool"));
    let review = json!({"reviewer": "A. Reviewer", "date": "2026-12-02"});
    fixture.edit_index(|index| index["entries"][0]["review"] = review.clone());
    let installer = fixture.installer();
    let plan = installer
        .plan(fixture.lock(&[&package]), true, None)
        .unwrap();

    // The pinned reader forbids a real catalog publication. Use a synthetic
    // success to check the existing wire shape independently of that guard.
    let receipt = json!({"scope": vec![7; 32], "generation": 1, "index": 0});
    let publication = Publication {
        generation: serde_json::from_value(json!(2)).unwrap(),
        phase: CommitPhase::Active,
        receipts: vec![serde_json::from_value(receipt.clone()).unwrap()],
    };
    let report = ModuleReport::Installed(InstallReport::new(&plan, publication));
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        json!({
            "plan": [{
                "module": "fixture/tool", "version": "1.0.0", "publisher": "fixture",
                "source": "fixture", "party": "community", "review": review,
            }],
            "generation": 2, "phase": "active", "receipts": [receipt],
        })
    );

    if cfg!(feature = "catalog-writer-draft") {
        return;
    }
    let before = fixture::files(&fixture.root);
    let mut events = Vec::new();
    let approval = plan.authorize(|_| true).unwrap();
    let error = installer
        .observed(&mut |event| events.push(event))
        .install(
            &plan,
            &approval,
            None,
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap_err();
    assert_eq!(error.code(), LifecycleCode::RollbackIncompatible);
    let [Event::Finished(report)] = events.as_slice() else {
        panic!("{events:?}")
    };
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        json!({"code": "rollback_incompatible"})
    );
    assert_eq!(fixture::files(&fixture.root), before);
}

fn install(
    fixture: &Fixture,
    control: &dyn LifecycleControl,
    sink: &mut impl FnMut(Event),
) -> Result<Publication, LifecycleError> {
    let installer = fixture.installer();
    let link = installer.capture_link(&fixture.link_dir("credential-canary"), &Uninterrupted)?;
    let plan = installer.plan(
        fixture.lock(&[&Package::linked(link.digest())]),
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
#[trace("FR-207-AC-1", "FR-207-AC-4", "FR-207-AC-5")]
fn two_commits_have_one_report_and_status_replays_no_effect() {
    use ModulePhase::{Active, Discovered, Installed, Unseen, Verified};
    use ScopePhase::{NeverEnrolled, Publishing, Settled};
    let fixture = Fixture::new();
    let mut events = Vec::new();
    let result = install(&fixture, &Uninterrupted, &mut |event| events.push(event)).unwrap();
    let [
        Event::Module(discovered),
        Event::Module(verified),
        Event::Scope(genesis),
        Event::Scope(first),
        Event::Scope(retained),
        Event::Module(installed),
        Event::Scope(second),
        Event::Scope(selected),
        Event::Module(active),
        Event::Finished(report),
    ] = events.as_slice()
    else {
        panic!("{events:?}")
    };
    assert_eq!((discovered.from, discovered.to), (Unseen, Discovered));
    assert_eq!((verified.from, verified.to), (Discovered, Verified));
    assert_eq!(verified.subject, discovered.subject);
    assert_eq!(genesis.from, NeverEnrolled);
    assert_eq!(first.from, genesis.to);
    let Publishing(receipt_generation) = first.to else {
        panic!()
    };
    assert_eq!(retained.from, first.to);
    assert_eq!(retained.to, Settled(receipt_generation));
    assert_eq!((installed.from, installed.to), (Verified, Installed));
    assert_eq!(installed.subject.artifact, verified.subject.artifact);
    assert_eq!(installed.subject.receipt, Some(result.receipts[0]));
    assert_eq!(second.from, retained.to);
    assert_eq!(second.to, Publishing(result.generation));
    assert_eq!(selected.from, second.to);
    assert_eq!(selected.to, Settled(result.generation));
    assert_eq!(selected.subject, genesis.subject);
    assert_eq!(active.subject, installed.subject);
    assert_eq!((active.from, active.to), (Installed, Active));
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        serde_json::to_value(&result).unwrap()
    );
    assert!(!format!("{events:?}").contains("credential-canary"));

    events.clear();
    let rows = fixture
        .installer()
        .observed(&mut |event| events.push(event))
        .list()
        .unwrap();
    let [Event::Finished(report)] = events.as_slice() else {
        panic!("{events:?}")
    };
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        serde_json::to_value(rows).unwrap()
    );
    assert!(!format!("{events:?}").contains("credential-canary"));

    // A clean repair sees the same absent marker as a writer interrupted
    // during retirement. The current reference is all a fresh reader knows.
    events.clear();
    fixture
        .installer()
        .observed(&mut |event| events.push(event))
        .repair(&Uninterrupted)
        .unwrap();
    assert!(
        matches!(events.as_slice(), [Event::Scope(change), Event::Finished(_)]
        if change.from == ScopePhase::Observed(result.generation)
            && change.to == Settled(result.generation))
    );
}

struct Interrupt(FailurePoint);

impl LifecycleControl for Interrupt {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == self.0 {
            return Err(io::Error::other("credential-canary"));
        }
        Ok(())
    }
}

#[test]
#[trace("FR-207-AC-2", "FR-207-AC-4", "FR-207-AC-5")]
fn failed_effects_never_promote_an_unconfirmed_generation() {
    for point in [
        FailurePoint::Staged,
        FailurePoint::DirectorySync,
        FailurePoint::GenesisReferenceSync,
        FailurePoint::EnrollmentSync,
        FailurePoint::ContentSync,
        FailurePoint::Prepared,
        FailurePoint::ReferenceSync,
        FailurePoint::RetireRemove,
        FailurePoint::RetireSync,
        FailurePoint::Installed,
    ] {
        let fixture = Fixture::new();
        let mut events = Vec::new();
        let error =
            install(&fixture, &Interrupt(point), &mut |event| events.push(event)).unwrap_err();
        let Some((Event::Finished(ModuleReport::Failed { code, committed }), prior)) =
            events.split_last()
        else {
            panic!("{point:?} {events:?}");
        };
        assert_eq!(*code, error.code());
        assert_eq!(
            committed.as_ref().map(|p| p.generation),
            error.committed().map(|p| p.generation)
        );
        assert!(!format!("{events:?}").contains("credential-canary"));
        let durable = matches!(
            point,
            FailurePoint::Installed | FailurePoint::RetireRemove | FailurePoint::RetireSync
        );
        assert_eq!(prior.iter().any(|event| matches!(event, Event::Module(change) if change.to == ModulePhase::Installed)), durable, "{point:?}");
        assert!(!prior.iter().any(|event| matches!(
            event,
            Event::Finished(_)
                | Event::Module(ix_lifecycle::Transition {
                    to: ModulePhase::Active,
                    ..
                })
        )));
        if point == FailurePoint::ReferenceSync {
            assert_eq!(*code, LifecycleCode::PublicationUncertain);
            assert!(
                matches!(prior.last(), Some(Event::Scope(change)) if change.to == ScopePhase::Uncertain)
            );
            events.clear();
            let repaired = fixture
                .installer()
                .observed(&mut |event| events.push(event))
                .repair(&Uninterrupted)
                .unwrap();
            assert!(
                matches!(events.as_slice(), [Event::Scope(change), Event::Finished(_)] if change.from == ScopePhase::Uncertain && change.to == ScopePhase::Settled(repaired.generation))
            );
        }
    }
}

#[test]
#[trace("FR-207-AC-2")]
fn activation_faults_preserve_only_the_last_confirmed_publication() {
    struct ActivationFault {
        installed: std::cell::Cell<bool>,
        stop: FailurePoint,
    }
    impl LifecycleControl for ActivationFault {
        fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
            if point == FailurePoint::Installed {
                self.installed.set(true);
            }
            if self.installed.get() && point == self.stop {
                return Err(io::Error::other("activation interrupted"));
            }
            Ok(())
        }
    }
    for stop in [
        FailurePoint::Prepared,
        FailurePoint::ReferenceSync,
        FailurePoint::RetireRemove,
        FailurePoint::RetireSync,
    ] {
        let fixture = Fixture::new();
        let fault = ActivationFault {
            installed: false.into(),
            stop,
        };
        let mut events = Vec::new();
        let error = install(&fixture, &fault, &mut |event| events.push(event)).unwrap_err();
        let Some((
            Event::Finished(ModuleReport::Failed {
                code,
                committed: Some(last),
            }),
            prior,
        )) = events.split_last()
        else {
            panic!("{stop:?} {events:?}")
        };
        assert_eq!(*code, error.code());
        let active = matches!(stop, FailurePoint::RetireRemove | FailurePoint::RetireSync);
        assert_eq!(
            last.phase,
            if active {
                CommitPhase::Active
            } else {
                CommitPhase::Installed
            }
        );
        assert_eq!(
            prior.iter().any(
                |event| matches!(event, Event::Module(change) if change.to == ModulePhase::Active)
            ),
            active
        );
        if stop == FailurePoint::RetireSync {
            let pending = ScopePhase::RetirementPending(last.generation);
            assert!(
                prior
                    .iter()
                    .any(|event| matches!(event, Event::Scope(change) if change.to == pending))
            );
            let installer = fixture.installer();
            assert_eq!(installer.list().unwrap()[0].receipt, last.receipts[0]);
            let mut repair = Vec::new();
            let publication = installer
                .observed(&mut |event| repair.push(event))
                .repair(&Uninterrupted)
                .unwrap();
            assert!(
                matches!(repair.as_slice(), [Event::Scope(change), Event::Finished(_)] if change.from == ScopePhase::Observed(last.generation) && change.to == ScopePhase::Settled(publication.generation))
            );
        }
    }
}

#[test]
#[trace("FR-207-AC-3")]
fn a_broken_writer_cannot_cancel_activation() {
    let fixture = Fixture::new();
    let mut writes = 0;
    let mut closed = |_: Event| {
        let mut output = std::io::Cursor::new(&mut [][..]);
        assert!(output.write_all(b"event").is_err());
        writes += 1;
    };
    let result = install(&fixture, &Uninterrupted, &mut closed).unwrap();
    assert_eq!(result.phase, CommitPhase::Active);
    assert_eq!(writes, 10);
    assert_eq!(
        fixture.installer().list().unwrap()[0].receipt,
        result.receipts[0]
    );
}
