// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The life of one throwaway environment, with teardown on every path (FR-185).

use ix_trace_rs::implements;

/// Where one environment is in its life.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum State {
    Reserved,
    Creating,
    Deploying,
    Running,
    Collecting,
    Deleting,
    Retaining,
    Deleted,
    Retained,
    Leftover,
}

impl State {
    const fn terminal(self) -> bool {
        matches!(self, Self::Deleted | Self::Retained | Self::Leftover)
    }

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Creating => "creating",
            Self::Deploying => "deploying",
            Self::Running => "running",
            Self::Collecting => "collecting diagnostics",
            Self::Deleting => "deleting",
            Self::Retaining => "retaining",
            Self::Deleted => "deleted",
            Self::Retained => "retained",
            Self::Leftover => "left over; run `ix local ephemeral cleanup`",
        }
    }
}

/// Why a stage did not succeed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Exited(u8),
    TimedOut,
    Interrupted,
    Unavailable,
}

impl Failure {
    pub(super) const fn exit_code(self) -> u8 {
        match self {
            Self::Exited(code) => code,
            Self::TimedOut => 124,
            Self::Interrupted => 130,
            Self::Unavailable => 1,
        }
    }
}

/// What the session reports as it goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Event {
    Entered(State),
    Failed(State, Failure),
    Diagnostics { saved: bool },
}

/// Effects of one environment.
pub(super) trait Environment {
    fn create(&mut self) -> Result<(), Failure>;
    fn deploy(&mut self) -> Result<(), Failure>;
    fn run(&mut self) -> Result<(), Failure>;
    fn collect(&mut self) -> Result<(), Failure>;
    fn delete(&mut self) -> Result<(), Failure>;
}

/// How the session ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Report {
    pub(super) end: State,
    pub(super) failure: Option<(State, Failure)>,
}

/// Owner of one reserved environment. Dropping an unfinished session tears it down.
pub(super) struct Session<E: Environment, O: FnMut(Event)> {
    environment: E,
    observer: O,
    state: State,
    keep: bool,
}

impl<E: Environment, O: FnMut(Event)> Session<E, O> {
    pub(super) fn new(environment: E, keep: bool, observer: O) -> Self {
        let mut session = Self {
            environment,
            observer,
            state: State::Reserved,
            keep,
        };
        session.enter(State::Reserved);
        session
    }

    /// Run every stage, then tear down.
    #[implements("FR-185-AC-1", "FR-185-AC-2", "FR-185-AC-3")]
    pub(super) fn drive(mut self) -> Report {
        let failure = [State::Creating, State::Deploying, State::Running]
            .into_iter()
            .find_map(|stage| {
                self.enter(stage);
                let outcome = match stage {
                    State::Creating => self.environment.create(),
                    State::Deploying => self.environment.deploy(),
                    _ => self.environment.run(),
                };
                outcome.err().map(|failure| (stage, failure))
            });
        if let Some((stage, failure)) = failure {
            (self.observer)(Event::Failed(stage, failure));
            self.enter(State::Collecting);
            let saved = self.environment.collect().is_ok();
            (self.observer)(Event::Diagnostics { saved });
        }
        self.teardown();
        Report {
            end: self.state,
            failure,
        }
    }

    fn enter(&mut self, state: State) {
        self.state = state;
        (self.observer)(Event::Entered(state));
    }

    fn teardown(&mut self) {
        // A panic during deletion must not delete twice.
        if self.state.terminal() || self.state == State::Deleting {
            return;
        }
        if self.keep {
            self.enter(State::Retaining);
            self.enter(State::Retained);
            return;
        }
        self.enter(State::Deleting);
        let end = match self.environment.delete() {
            Ok(()) => State::Deleted,
            Err(_) => State::Leftover,
        };
        self.enter(end);
    }
}

impl<E: Environment, O: FnMut(Event)> Drop for Session<E, O> {
    fn drop(&mut self) {
        self.teardown();
    }
}
