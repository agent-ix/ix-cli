// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The life of one throwaway environment, with teardown on every path (FR-185).

use std::fmt;
use std::path::PathBuf;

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

/// Why something of an environment may still exist.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Remaining {
    /// Another daemon answers at the recorded address.
    OtherDaemon,
    /// The daemon did not prove that the cluster is gone.
    Cluster(String),
    /// The cluster is gone, and its host data is not.
    HostData(PathBuf),
    /// Everything is gone except the record.
    Record,
}

impl fmt::Display for Remaining {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OtherDaemon => {
                f.write_str("another Docker daemon answers at the recorded address")
            }
            Self::Cluster(reason) => f.write_str(reason),
            Self::HostData(path) => write!(f, "host data remains in {}", path.display()),
            Self::Record => f.write_str("the ownership record could not be removed"),
        }
    }
}

/// What the session reports as it goes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Event {
    Entered(State),
    Failed(State, Failure),
    Diagnostics { saved: bool },
    Remaining(Remaining),
}

/// Effects of one environment.
pub(super) trait Environment {
    fn create(&mut self) -> Result<(), Failure>;
    fn deploy(&mut self) -> Result<(), Failure>;
    fn run(&mut self) -> Result<(), Failure>;
    fn collect(&mut self) -> Result<(), Failure>;
    /// Succeeds only when nothing of the environment is left.
    fn delete(&mut self) -> Result<(), Remaining>;
}

/// How the session ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Report {
    pub(super) end: State,
    pub(super) failure: Option<(State, Failure)>,
}

impl Report {
    /// Exit status of the run.
    #[implements("FR-185-AC-2", "FR-185-AC-3")]
    pub(super) fn exit_code(self) -> u8 {
        match self.failure {
            Some((_, failure)) => failure.exit_code(),
            None => u8::from(self.end == State::Leftover),
        }
    }

    /// Whether the exit status is that of the command, which started and failed.
    pub(super) const fn command_failed(self) -> bool {
        matches!(self.failure, Some((State::Running, Failure::Exited(_))))
    }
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
            Err(remaining) => {
                (self.observer)(Event::Remaining(remaining));
                State::Leftover
            }
        };
        self.enter(end);
    }
}

impl<E: Environment, O: FnMut(Event)> Drop for Session<E, O> {
    fn drop(&mut self) {
        self.teardown();
    }
}
