// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bootstrap effects and their redacted lifecycle evidence.

use ix_lifecycle::Transition;

use super::*;
use crate::identity::events::{AdministratorBootstrap, IdentityCompletion};

#[test]
#[trace("FR-207-AC-1", "FR-207-AC-2", "FR-207-AC-4")]
fn lifecycle_seed_only_claims_confirmed_publication() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let transition =
        |from, to| IdentityEvent::Bootstrap(Transition::new(AdministratorBootstrap, from, to));
    for (reply, publish_fails, terminal, code, writes) in [
        (
            Some(credential_reply()?),
            false,
            Some(BootstrapState::Published),
            None,
            1,
        ),
        (
            Some(credential_reply()?),
            true,
            Some(BootstrapState::Unresolved),
            Some(Code::Unresolved),
            1,
        ),
        (
            Some(error_reply(2, "admin_exists")),
            false,
            Some(BootstrapState::Unresolved),
            Some(Code::Unresolved),
            0,
        ),
        (None, false, None, Some(Code::Unresolved), 0),
    ] {
        let fixture = ExecutorFixture {
            publish_fails,
            ..ExecutorFixture::default()
        };
        if let Some(reply) = reply {
            fixture.replies.borrow_mut().push_back(reply);
        }
        let context = fixture.context(dir.path())?;
        let mut events = Vec::new();
        let result = seed_admin_observed(
            &fixture,
            &context,
            &|_| Ok(Fake::elevated().api(None)),
            "example.test",
            &mut |event| {
                if matches!(
                    event,
                    IdentityEvent::Bootstrap(Transition {
                        to: BootstrapState::Seeding,
                        ..
                    })
                ) {
                    assert_eq!(
                        *fixture.writes.borrow(),
                        0,
                        "seed evidence must precede publication"
                    );
                }
                events.push(event);
            },
        );
        assert_eq!(result.as_ref().err().map(|error| error.code), code);
        assert_eq!(*fixture.writes.borrow(), writes);
        let mut expected = vec![transition(
            BootstrapState::Unavailable,
            BootstrapState::Unproven,
        )];
        if let Some(terminal) = terminal {
            expected.push(transition(
                BootstrapState::Unproven,
                BootstrapState::Seeding,
            ));
            expected.push(transition(BootstrapState::Seeding, terminal));
        } else {
            expected.push(transition(
                BootstrapState::Unproven,
                BootstrapState::Unresolved,
            ));
        }
        expected.push(IdentityEvent::Finished(IdentityCompletion {
            bootstrap: terminal.or(Some(BootstrapState::Unresolved)),
            error: code.map(Code::as_str),
            ..IdentityCompletion::default()
        }));
        assert_eq!(events, expected);
        assert!(!format!("{events:?}").contains(SECRET_SENTINEL));
    }
    Ok(())
}

#[test]
#[trace("FR-207-AC-3")]
fn lifecycle_closed_seed_sink_preserves_effects_and_outcome()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let run = |sink: &mut dyn EventSink<IdentityEvent>| -> Result<_, Box<dyn std::error::Error>> {
        let fixture = ExecutorFixture::default();
        fixture.replies.borrow_mut().push_back(credential_reply()?);
        let context = fixture.context(dir.path())?;
        let result = seed_admin_observed(
            &fixture,
            &context,
            &|_| Ok(Fake::elevated().api(None)),
            "example.test",
            sink,
        );
        Ok((
            result
                .map(|report| report.0.is_some())
                .map_err(|error| error.code),
            fixture.log.into_inner(),
            fixture.writes.into_inner(),
        ))
    };
    let mut events = Vec::new();
    let working = run(&mut |event| events.push(event))?;
    let (sender, receiver) = std::sync::mpsc::channel();
    drop(receiver);
    let mut failures = 0;
    let closed = run(&mut |event| {
        if sender.send(event).is_err() {
            failures += 1;
        }
    })?;
    assert_eq!(working, closed);
    assert_eq!(working.0, Ok(true));
    assert_eq!(working.2, 1);
    assert_eq!(failures, events.len());
    Ok(())
}

#[test]
#[trace("FR-207-AC-2")]
fn a_named_administrator_refusal_does_not_claim_recovery() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempfile::tempdir()?;
    let fixture = ExecutorFixture::default();
    fixture
        .replies
        .borrow_mut()
        .push_back(error_reply(4, "no_admin_found"));
    let context = fixture.context(root.path())?;
    let elevated = Fake::elevated();
    let client = Client::with_principals(&fixture, &context, &elevated);
    let mut events = Vec::new();
    let mut sink = |event| events.push(event);
    let mut observer = Events::new(&mut sink);
    let selector = Selector::parse(Some("operator"))?;
    let result = recover_observed(&client, selector.as_ref(), "example.test", &mut observer);
    assert_eq!(
        result.err().map(|failure| failure.code),
        Some(Code::Missing)
    );
    observer.finish(Some(Code::Missing.as_str()));
    assert_eq!(*fixture.writes.borrow(), 0);
    assert_eq!(
        events,
        [
            IdentityEvent::Bootstrap(Transition::new(
                AdministratorBootstrap,
                BootstrapState::Unavailable,
                BootstrapState::Unproven,
            )),
            IdentityEvent::Finished(IdentityCompletion {
                bootstrap: Some(BootstrapState::Unproven),
                error: Some(Code::Missing.as_str()),
                ..IdentityCompletion::default()
            }),
        ]
    );
    Ok(())
}
