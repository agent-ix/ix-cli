// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Settings stage events from the version-bound mutation and readback flow.

use super::*;
use crate::identity::events::{IdentityCompletion, IdentityEvent};

#[test]
#[trace("FR-207-AC-2", "FR-207-AC-4", "FR-207-AC-5")]
fn lifecycle_settings_distinguishes_partial_rollout_from_settled() -> Result<(), Failure> {
    let canary = "fixture-smtp-lifecycle-canary";
    for (interference, expected_early) in [(false, None), (true, Some(Code::Conflict))] {
        let fixture = Recorded::default();
        if interference {
            fixture
                .credential_change
                .set(Some((ChangeStage::DuringRollout, SecretChange::Replace)));
        }
        let mut emitted = Vec::new();
        let mut sink = |event| emitted.push(event);
        let mut events = Events::new(&mut sink);
        let result = run_observed(
            request(Command::EmailEnable(Smtp {
                host: "smtp.example.test".into(),
                port: 587,
                user: "fixture".into(),
                from: "user@example.test".into(),
                starttls: true,
                password_input: true,
            })),
            &fixture,
            || Ok(Zeroizing::new(canary.into())),
            &mut events,
        );
        events.finish(result.as_ref().err().map(|error| error.code.as_str()));
        assert_eq!(
            result.as_ref().err().map(|error| error.code),
            expected_early
        );
        let mut expected = vec![
            IdentityEvent::Settings(SettingsStage::Admitted),
            IdentityEvent::Settings(SettingsStage::SecretWritten),
            IdentityEvent::Settings(SettingsStage::ConfigWritten),
            IdentityEvent::Settings(SettingsStage::RollingOut),
        ];
        let last = if interference {
            SettingsStage::RollingOut
        } else {
            expected.push(IdentityEvent::Settings(SettingsStage::Settled));
            SettingsStage::Settled
        };
        expected.push(IdentityEvent::Finished(IdentityCompletion {
            settings: Some(last),
            error: expected_early.map(Code::as_str),
            ..IdentityCompletion::default()
        }));
        assert_eq!(emitted, expected);
        assert!(!format!("{emitted:?}").contains(canary));

        emitted.clear();
        let mut sink = |event| emitted.push(event);
        let mut events = Events::new(&mut sink);
        run_observed(
            request(Command::EmailShow),
            &fixture,
            || Err(Failure::protocol()),
            &mut events,
        )?;
        events.finish(None);
        assert_eq!(
            emitted,
            [IdentityEvent::Finished(IdentityCompletion::default())]
        );
    }
    Ok(())
}
