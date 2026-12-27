// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Run with `cargo kani --manifest-path crates/ix-marketplace/verification/Cargo.toml -j4 --output-format terse`.
//! IDs represent opaque equality classes. Filesystem ownership, locks, and the
//! construction of the real plans and decisions are exercised by host tests.

#![forbid(unsafe_code)]

#[path = "../src/lifecycle/invariants.rs"]
mod invariants;

use invariants::{ObservedReference, expanded_size, observed_reference};
use invariants::{approved, grants, may_reclaim, trusted, valid_activation, valid_member};

// FR-061-AC-4. Every byte and length up to six, including a/../b.
#[kani::proof]
#[kani::unwind(8)]
fn admitted_paths_stay_relative() {
    let bytes: [u8; 6] = kani::any();
    let len = usize::from(kani::any::<u8>()).min(bytes.len());
    let path = &bytes[..len];
    if valid_member(path) {
        assert!(!path.is_empty());
        for (index, &byte) in path.iter().enumerate() {
            if byte == b'/' {
                assert!(index > 0 && index + 1 < len);
                assert!(!matches!(path[index - 1], b'/' | b'.'));
            } else {
                assert!(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
            }
        }
        assert_ne!(path[len - 1], b'.');
    }
    assert!(valid_member(b"a/.x-1"));
}

// FR-061-AC-4. Insert either traversal component at any boundary in an
// otherwise admitted three-segment path, including both ends.
#[kani::proof]
#[kani::unwind(11)]
fn a_traversal_component_never_enters_a_staged_path() {
    let insertion: usize = kani::any();
    kani::assume(insertion <= 3);
    let parent: bool = kani::any();
    let traversal: &[u8] = if parent { b".." } else { b"." };
    let mut path = [0; 9];
    let mut len = 0;
    for segment in 0..4 {
        if segment != 0 {
            path[len] = b'/';
            len += 1;
        }
        if segment == insertion {
            for &byte in traversal {
                path[len] = byte;
                len += 1;
            }
        } else {
            let letter: u8 = kani::any();
            kani::assume(letter.is_ascii_alphanumeric());
            path[len] = letter;
            len += 1;
        }
    }
    assert!(!valid_member(&path[..len]));
}

// FR-061-AC-4. An independent wider sum defines the acceptance rule for every u64 input.
#[kani::proof]
fn expanded_size_never_wraps_or_bypasses_either_ceiling() {
    let (used, member, member_limit, expanded_limit): (u64, u64, u64, u64) = kani::any();
    let result = expanded_size(used, member, member_limit, expanded_limit);
    let exact = u128::from(used) + u128::from(member);
    assert_eq!(
        result.map(u128::from),
        (member <= member_limit && exact <= u128::from(expanded_limit)).then_some(exact)
    );
}

// FR-063-AC-6, FR-063-AC-7, FR-063-AC-11. The owner fact comes from the caller.
#[kani::proof]
fn cleanup_never_locks_foreign_or_referenced_candidates() {
    let (owned, referenced, acquired): (bool, bool, bool) = kani::any();
    let mut attempted = false;
    let allowed = may_reclaim(owned, referenced, || {
        attempted = true;
        acquired
    });
    assert_eq!(attempted, owned && !referenced);
    assert_eq!(allowed, attempted && acquired);
}

// FR-061-AC-3. Empty, single and two-decision lists, including conflicting IDs.
#[kani::proof]
#[kani::unwind(4)]
fn trust_selects_the_first_exact_provenance() {
    type Decision = (Option<u8>, (u8, u8), u8, u64);
    let entries: [Option<Decision>; 2] = kani::any();
    let project: Option<u8> = kani::any();
    let (module, digest, source): (u8, u8, u8) = kani::any();
    let selected = trusted(
        entries.into_iter().flatten(),
        project,
        (module, digest),
        source,
    );
    let mut expected = None;
    for (scope, (id, bytes), origin, grant) in entries.into_iter().flatten() {
        if (scope, id, bytes, origin) == (project, module, digest, source) {
            expected = Some(grant);
            break;
        }
    }
    assert_eq!(selected, expected);
}

// FR-130-AC-3. Opaque command IDs represent the entire route, including subcommands.
#[kani::proof]
fn dispatch_requires_exact_command_and_generation() {
    type Binding = (Option<u8>, u8, u8, u8, u8, (u8, u8));
    let requested: Binding = kani::any();
    let recorded: Binding = kani::any();
    let state: u32 = kani::any();
    let authority: u32 = kani::any();
    let name = kani::any::<bool>().then_some("cmd");
    let route: &[&str] = if kani::any() {
        &[]
    } else if kani::any() {
        &["cmd"]
    } else {
        &["other"]
    };
    let permitted = grants(&state, &authority, name, route, requested, recorded);
    let (project, module, receipt, activation, command, (op, version)) = requested;
    assert_eq!(
        permitted,
        state == authority
            && name.is_some()
            && route.first() == Some(&"cmd")
            && recorded.0 == project
            && recorded.1 == module
            && recorded.2 == receipt
            && recorded.3 == activation
            && recorded.4 == command
            && recorded.5.0 == op
            && recorded.5.1 == version
    );
}

// FR-062-AC-1. The opaque seal includes generation, selection, scope and action.
#[kani::proof]
fn approval_cannot_cross_plans_scopes_or_actions() {
    let seal: (u64, u32, u8, u8) = kani::any();
    let plan: (u64, u32, u8, u8) = kani::any();
    let scope: u8 = kani::any();
    let action: u8 = kani::any();
    let accepts = approved(&seal, &plan, (plan.2, plan.3), (scope, action));
    assert_eq!(
        accepts,
        seal.0 == plan.0
            && seal.1 == plan.1
            && seal.2 == plan.2
            && seal.3 == plan.3
            && seal.2 == scope
            && seal.3 == action
    );
}

// FR-063-AC-5. Arbitrary generations, two scope classes of 32 bits and two trust IDs.
#[kani::proof]
#[kani::unwind(4)]
fn activation_cannot_come_from_a_future_or_foreign_snapshot() {
    let (scope, expected): (u32, u32) = kani::any();
    let (generation, snapshot): (u64, u64) = kani::any();
    let ids: [u64; 2] = kani::any();
    let accepted = valid_activation(scope, expected, generation, snapshot, ids);
    assert_eq!(
        accepted,
        scope == expected && generation != 0 && generation <= snapshot && ids[0] > 0 && ids[1] > 0
    );
}

// FR-063-AC-3 and FR-063-AC-8. Scope values stand for opaque identity classes.
#[kani::proof]
fn recovery_cannot_confirm_a_different_reference_or_an_invalid_intent() {
    let format: u8 = kani::any();
    let (marker_scope, enrolled_scope): (u32, u32) = kani::any();
    let (predecessor, successor, observed): (u64, u64, u64) = kani::any();
    let result = observed_reference(
        (format, &marker_scope),
        (1, &enrolled_scope),
        predecessor,
        successor,
        observed,
    );
    let valid_intent = format == 1 && marker_scope == enrolled_scope && predecessor < successor;
    assert_eq!(
        result == Some(ObservedReference::Predecessor),
        valid_intent && observed == predecessor
    );
    assert_eq!(
        result == Some(ObservedReference::Successor),
        valid_intent && observed == successor
    );
    assert_eq!(
        result.is_none(),
        !valid_intent || (observed != predecessor && observed != successor)
    );
}
