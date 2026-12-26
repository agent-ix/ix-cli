// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Standalone Kani harness for the exact policy module. Importing the source
//! directly keeps storage, networking, and platform dependencies out of the proof.
//! Run with `kani crates/ix-secrets/verification/policy_kani.rs`.

#![forbid(unsafe_code)]

use std::cell::Cell;

#[path = "../src/policy.rs"]
mod policy;

use policy::{
    AgeMutation, AgeSelection, AgeWriteRefusal, BackendMode, BackendPlan, SharedWriter,
    authorize_age_write, authorizes_catalog, select_backend,
};

fn arbitrary_mode() -> BackendMode {
    if kani::any() {
        BackendMode::Auto
    } else if kani::any() {
        BackendMode::Keyring
    } else {
        BackendMode::AgeFile
    }
}

#[kani::proof]
fn initial_selection_obeys_mode_and_preserves_failure_identity() {
    let mode = arbitrary_mode();
    let probe: Result<(), u64> = kani::any();
    let age: Result<(), u64> = kani::any();
    let probe_called = Cell::new(false);
    let age_called = Cell::new(false);

    let decision = select_backend(
        None,
        mode,
        || {
            assert!(!age_called.get(), "keyring probe precedes age validation");
            probe_called.set(true);
            probe
        },
        || {
            age_called.set(true);
            age
        },
    );

    assert_eq!(probe_called.get(), mode != BackendMode::AgeFile);
    assert_eq!(
        age_called.get(),
        mode == BackendMode::AgeFile || (mode == BackendMode::Auto && probe.is_err()),
    );
    if age_called.get() {
        match age {
            Err(error) => assert_eq!(decision, Err(error)),
            Ok(()) => {
                let fallback = probe.err().filter(|_| probe_called.get());
                assert_eq!(decision, Ok(BackendPlan::AgeFile { fallback }));
            }
        }
    } else {
        assert_eq!(decision, probe.map(|()| BackendPlan::Keyring));
    }
}

#[kani::proof]
fn recorded_success_or_failure_is_returned_without_observations() {
    let recorded = if kani::any() {
        Err(kani::any::<u64>())
    } else if kani::any() {
        Ok(BackendPlan::Keyring)
    } else {
        Ok(BackendPlan::AgeFile {
            fallback: kani::any(),
        })
    };

    let decision = select_backend(
        Some(recorded),
        arbitrary_mode(),
        || panic!("recorded decision must skip keyring"),
        || panic!("recorded decision must skip age validation"),
    );

    assert_eq!(decision, recorded);
}

#[kani::proof]
fn shared_age_mutations_follow_the_writer_and_the_operation() {
    let mutation = if kani::any() {
        AgeMutation::Entry
    } else {
        AgeMutation::Import
    };
    let writer = if kani::any() {
        SharedWriter::Npm
    } else {
        SharedWriter::Rust
    };
    let decision = match (mutation, writer) {
        (AgeMutation::Entry, SharedWriter::Npm) => Err(AgeWriteRefusal::SharedReadOnly),
        (AgeMutation::Entry, SharedWriter::Rust) => Ok(()),
        (AgeMutation::Import, _) => Err(AgeWriteRefusal::IsolatedSelectionRequired),
    };

    assert_eq!(
        authorize_age_write(AgeSelection::Shared, writer, mutation),
        decision
    );
    assert_eq!(
        authorize_age_write(AgeSelection::Isolated, writer, mutation),
        Ok(())
    );
}

#[kani::proof]
fn catalog_authority_requires_both_exact_equalities() {
    // These integers represent opaque identity components. Real source and
    // reference types must implement the intended equality at the caller boundary.
    let requested: (u32, u32, u32, u32) = kani::any();
    let registered: Option<(u32, u32, u32, u32)> = kani::any();
    let requested_reference: u32 = kani::any();
    let registered_reference: Option<u32> = kani::any();

    let authorized = authorizes_catalog(
        &requested,
        registered.as_ref(),
        &requested_reference,
        registered_reference.as_ref(),
    );

    if let (Some(source), Some(reference)) = (registered, registered_reference) {
        let (root, id, publisher, endpoint) = requested;
        assert_eq!(
            authorized,
            source.0 == root
                && source.1 == id
                && source.2 == publisher
                && source.3 == endpoint
                && reference == requested_reference,
        );
    } else {
        assert!(!authorized, "missing registry data denies access");
    }
}
