// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use ix_trace_rs::trace;

use super::invariants::{approved, grants, may_reclaim, trusted, valid_activation, valid_member};

#[test]
#[trace("FR-061-AC-4")]
fn member_bounds_include_separators_and_the_final_segment() {
    assert!(valid_member(&[b'a'; 1024]));
    assert!(!valid_member(&[b'a'; 1025]));
    let deepest = "a/".repeat(63) + ".file";
    assert!(valid_member(deepest.as_bytes()));
    assert!(!valid_member(format!("{deepest}/child").as_bytes()));
    for rejected in ["/x", "a/../b", "a//b", "x.", "x\\y", "C:/x"] {
        assert!(!valid_member(rejected.as_bytes()));
    }
}

#[test]
#[trace("FR-063-AC-6", "FR-063-AC-7", "FR-063-AC-11")]
#[expect(
    clippy::panic,
    reason = "the lock must not be read when ownership already decides"
)]
fn cleanup_requires_ownership_unreachability_and_a_free_lock() {
    assert!(!may_reclaim(false, false, || panic!("foreign lock")));
    assert!(!may_reclaim(true, true, || panic!("live lock")));
    assert!(!may_reclaim(true, false, || false));
    assert!(may_reclaim(true, false, || true));
}

#[test]
#[trace("FR-061-AC-3")]
fn identical_bytes_from_another_source_need_their_own_trust() {
    let decisions = [
        (None, "bytes", "catalog", 14),
        (Some("app"), "bytes", "link", 21),
    ];
    assert_eq!(
        trusted(decisions.into_iter(), Some("app"), "bytes", "catalog"),
        None
    );
    assert_eq!(
        trusted(decisions.into_iter(), Some("app"), "bytes", "link"),
        Some(21)
    );
}

#[test]
#[trace("FR-130-AC-3")]
fn operation_cannot_reuse_a_prior_activation() {
    let command = ["demo", "run"];
    let recorded = (1, command, "read");
    assert!(grants(
        "state",
        "state",
        Some("demo"),
        &command,
        recorded,
        recorded
    ));
    assert!(!grants(
        "state",
        "state",
        Some("demo"),
        &command,
        (2, command, "read"),
        recorded
    ));
}

#[test]
#[trace("FR-062-AC-1")]
fn receipt_approval_binds_the_requested_action() {
    let plan = ("project", "remove");
    assert!(approved(&plan, &plan, plan, plan));
    assert!(!approved(&plan, &plan, plan, ("project", "activate")));
}

#[test]
#[trace("FR-063-AC-5")]
fn older_activations_survive_only_with_valid_trust_ids() {
    assert!(valid_activation(42, 42, 1, 2, [1, 8]));
    assert!(!valid_activation(42, 42, 1, 2, [1, 0]));
    assert!(!valid_activation(42, 42, 2, 1, [1, 8]));
}
