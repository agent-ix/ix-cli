// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared contracts for observable and testable application lifecycles.

#![forbid(unsafe_code)]

use std::time::{Instant, SystemTime};

/// One observed state change for a subject.
///
/// The transition is emitted only after the new state has evidence. A missing
/// prior state can be represented by using `Option<State>` for `State`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transition<Subject, State> {
    /// The stateful object that changed.
    pub subject: Subject,
    /// The state supported before the effect.
    pub from: State,
    /// The state supported after the effect.
    pub to: State,
}

impl<Subject, State> Transition<Subject, State> {
    /// Records one evidenced state change.
    #[must_use]
    pub const fn new(subject: Subject, from: State, to: State) -> Self {
        Self { subject, from, to }
    }
}

/// Receives typed lifecycle events without affecting operation results.
///
/// A sink handles its own output failures. Implementations must not panic or
/// feed a consumer failure back into the lifecycle operation.
pub trait EventSink<Event> {
    /// Delivers one event to this consumer.
    fn emit(&mut self, event: Event);
}

impl<Event, Consumer> EventSink<Event> for Consumer
where
    Consumer: FnMut(Event),
{
    fn emit(&mut self, event: Event) {
        self(event);
    }
}

/// Supplies monotonic deadlines and wall-clock timestamps to lifecycles.
pub trait Clock {
    /// Returns the current monotonic instant for elapsed-time and deadline work.
    fn monotonic_now(&self) -> Instant;

    /// Returns the current wall time for persisted timestamps and reports.
    fn wall_now(&self) -> SystemTime;
}

/// Uses the operating system's monotonic and wall clocks.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn monotonic_now(&self) -> Instant {
        Instant::now()
    }

    fn wall_now(&self) -> SystemTime {
        SystemTime::now()
    }
}
