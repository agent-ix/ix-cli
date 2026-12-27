// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Typed evidence of local identity effects (FR-207).

use ix_lifecycle::{EventSink, Transition};

use super::{Code, Failure};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BootstrapState {
    Unavailable,
    Unproven,
    Seeding,
    Recovering,
    Published,
    Operational,
    Unresolved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AdministratorBootstrap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SettingsStage {
    Admitted,
    SecretWritten,
    ConfigWritten,
    RollingOut,
    Settled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExchangeEffect {
    Invitation,
    CreationReadback,
    Revocation,
    Claim,
    Reset,
    PasswordGrant,
    Rotation,
    AccountLookup,
    Membership,
    Vault,
    TestEmail,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct IdentityCompletion {
    pub(crate) bootstrap: Option<BootstrapState>,
    pub(crate) settings: Option<SettingsStage>,
    pub(crate) error: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum IdentityEvent {
    Bootstrap(Transition<AdministratorBootstrap, BootstrapState>),
    Settings(SettingsStage),
    Exchange(ExchangeEffect, Result<(), Code>),
    Finished(IdentityCompletion),
}

pub(super) struct Events<'a> {
    sink: &'a mut dyn EventSink<IdentityEvent>,
    report: IdentityCompletion,
}

impl<'a> Events<'a> {
    pub(super) fn new(sink: &'a mut dyn EventSink<IdentityEvent>) -> Self {
        Self {
            sink,
            report: IdentityCompletion::default(),
        }
    }

    pub(super) fn bootstrap(&mut self, to: BootstrapState) {
        let from = self.report.bootstrap.unwrap_or(BootstrapState::Unavailable);
        if from == to {
            return;
        }
        self.report.bootstrap = Some(to);
        self.sink.emit(IdentityEvent::Bootstrap(Transition::new(
            AdministratorBootstrap,
            from,
            to,
        )));
    }

    pub(super) fn settings(&mut self, stage: SettingsStage) {
        self.report.settings = Some(stage);
        self.sink.emit(IdentityEvent::Settings(stage));
    }

    pub(super) fn exchange<T>(&mut self, effect: ExchangeEffect, result: &Result<T, Failure>) {
        self.sink.emit(IdentityEvent::Exchange(
            effect,
            result.as_ref().map(|_| ()).map_err(|error| error.code),
        ));
    }

    pub(super) fn finish(self, error: Option<&'static str>) {
        self.sink.emit(IdentityEvent::Finished(IdentityCompletion {
            error,
            ..self.report
        }));
    }
}
