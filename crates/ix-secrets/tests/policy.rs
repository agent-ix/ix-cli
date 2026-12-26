// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exhaustive finite-domain tests of the production credential policy.

use std::cell::Cell;

use ix_secrets::policy::{
    AgeMutation, AgeSelection, AgeWriteRefusal, BackendMode, BackendPlan, SharedWriter,
    authorize_age_write, authorizes_catalog, select_backend,
};
use ix_trace_rs::trace;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Failure {
    Locked,
    Unavailable,
    InvalidAge,
}

const MODES: [BackendMode; 3] = [
    BackendMode::Auto,
    BackendMode::Keyring,
    BackendMode::AgeFile,
];
const PROBES: [Result<(), Failure>; 3] = [Ok(()), Err(Failure::Locked), Err(Failure::Unavailable)];
const AGE: [Result<(), Failure>; 2] = [Ok(()), Err(Failure::InvalidAge)];

/// spec-correctness: row=FR-078-AC-7 property=universal extraction=extractable origin=regex
#[trace("FR-078-AC-7")]
#[test]
fn initial_mode_observes_only_its_eligible_backends() {
    for mode in MODES {
        for probe in PROBES {
            for age in AGE {
                let probe_accessed = Cell::new(false);
                let age_accessed = Cell::new(false);
                let result = select_backend(
                    None,
                    mode,
                    || {
                        probe_accessed.set(true);
                        probe
                    },
                    || {
                        age_accessed.set(true);
                        age
                    },
                );
                let use_age =
                    mode == BackendMode::AgeFile || (mode == BackendMode::Auto && probe.is_err());
                assert_eq!(probe_accessed.get(), mode != BackendMode::AgeFile);
                assert_eq!(age_accessed.get(), use_age);
                if use_age {
                    let fallback = probe.err().filter(|_| mode == BackendMode::Auto);
                    assert_eq!(result, age.map(|()| BackendPlan::AgeFile { fallback }));
                } else {
                    assert_eq!(result, probe.map(|()| BackendPlan::Keyring));
                }
            }
        }
    }
}

/// spec-correctness: row=FR-078-AC-8 property=universal extraction=extractable origin=regex
#[trace("FR-078-AC-8")]
#[test]
fn recorded_selection_is_invariant_under_new_observations() {
    let decisions = [
        Ok(BackendPlan::Keyring),
        Ok(BackendPlan::AgeFile { fallback: None }),
        Ok(BackendPlan::AgeFile {
            fallback: Some(Failure::Locked),
        }),
        Ok(BackendPlan::AgeFile {
            fallback: Some(Failure::Unavailable),
        }),
        Err(Failure::Locked),
        Err(Failure::Unavailable),
        Err(Failure::InvalidAge),
    ];
    for recorded in decisions {
        for mode in MODES {
            for probe in PROBES {
                for age in AGE {
                    let accesses = Cell::new(0);
                    let result = select_backend(
                        Some(recorded),
                        mode,
                        || {
                            accesses.set(accesses.get() + 1);
                            probe
                        },
                        || {
                            accesses.set(accesses.get() + 1);
                            age
                        },
                    );
                    assert_eq!(result, recorded);
                    assert_eq!(accesses.get(), 0);
                }
            }
        }
    }
}

#[trace("FR-080-AC-5", "FR-204-AC-5")]
#[test]
fn shared_age_is_written_only_after_a_takeover_and_never_imported() {
    use AgeMutation::{Entry, Import};
    use AgeSelection::{Isolated, Shared};
    use AgeWriteRefusal::{IsolatedSelectionRequired, SharedReadOnly};
    use SharedWriter::{Npm, Rust};

    for (selection, writer, mutation, decision) in [
        (Shared, Npm, Entry, Err(SharedReadOnly)),
        (Shared, Rust, Entry, Ok(())),
        (Shared, Npm, Import, Err(IsolatedSelectionRequired)),
        (Shared, Rust, Import, Err(IsolatedSelectionRequired)),
        (Isolated, Npm, Entry, Ok(())),
        (Isolated, Rust, Entry, Ok(())),
        (Isolated, Npm, Import, Ok(())),
        (Isolated, Rust, Import, Ok(())),
    ] {
        assert_eq!(
            authorize_age_write(selection, writer, mutation),
            decision,
            "{selection:?} {writer:?} {mutation:?}"
        );
    }
}

/// spec-correctness: row=FR-083-AC-5 property=universal extraction=extractable origin=regex
#[trace("FR-083-AC-5")]
#[test]
fn catalog_authority_requires_both_exact_registry_and_private_reference() {
    let requested = [0; 5];
    for mask in 0_u8..32 {
        let registered = std::array::from_fn(|bit| (mask >> bit) & 1);
        for registry_present in [false, true] {
            for registered_reference in [None, Some(&0_u8), Some(&1_u8)] {
                let decision = authorizes_catalog(
                    &requested,
                    registry_present.then_some(&registered),
                    &0_u8,
                    registered_reference,
                );
                assert_eq!(
                    decision,
                    registry_present && mask == 0 && registered_reference == Some(&0)
                );
            }
        }
    }
}
