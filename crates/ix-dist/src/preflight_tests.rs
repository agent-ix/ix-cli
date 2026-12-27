// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Candidate compatibility probes have a fixed wall-clock bound.

use std::process::Command;
use std::time::{Duration, Instant};

use ix_trace_rs::trace;

use super::{run_bounded, run_bounded_output};

#[trace("FR-214-AC-3", "FR-214-AC-8", "FR-214-AC-11")]
#[test]
fn candidate_probe_kills_a_hung_process() -> std::io::Result<()> {
    let mut command = Command::new("sleep");
    command.arg("5");
    let began = Instant::now();

    let error = run_bounded(command, Duration::from_millis(100))
        .expect_err("a sleeping candidate command must time out");

    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(began.elapsed() < Duration::from_secs(2));
    Ok(())
}

#[trace("FR-214-AC-3", "FR-214-AC-8", "FR-214-AC-11")]
#[test]
fn candidate_identity_output_is_capped() -> std::io::Result<()> {
    let command = Command::new("yes");
    let began = Instant::now();

    let error = run_bounded_output(command, Duration::from_secs(2), 1024)
        .expect_err("an unbounded candidate output must be rejected");

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(began.elapsed() < Duration::from_secs(2));
    Ok(())
}
