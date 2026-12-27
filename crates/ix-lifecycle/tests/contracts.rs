// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Transitions, event sinks and the system clock through the public API.

use ix_lifecycle::{Clock, EventSink, SystemClock, Transition};

#[test]
fn transition_keeps_its_subject_and_both_evidenced_states() {
    let transition = Transition::new("module/alpha", "inactive", "active");

    assert_eq!(transition.subject, "module/alpha");
    assert_eq!(transition.from, "inactive");
    assert_eq!(transition.to, "active");
}

#[test]
fn closure_sink_receives_one_typed_event() {
    let mut found = None;
    let mut sink = |event| found = Some(event);
    sink.emit(Transition::new("cluster/local", "stopped", "running"));

    assert_eq!(
        found,
        Some(Transition::new("cluster/local", "stopped", "running"))
    );
}

#[test]
fn system_clock_supplies_both_clock_domains() {
    let clock = SystemClock;
    let monotonic = clock.monotonic_now();
    let wall = clock.wall_now();

    assert!(clock.monotonic_now() >= monotonic);
    assert!(clock.wall_now() >= wall);
}
