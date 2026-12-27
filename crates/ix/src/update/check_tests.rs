// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Explicit cache errors and pre-epoch update checks (FR-213).

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ix_marketplace::GitRevision;
use ix_trace_rs::trace;
use std::cell::Cell;
use std::fs;
use std::path::Path;

use super::{CacheError, CheckCache, CheckRecord, ClockError};
use crate::update::owner::CargoInstall;
use crate::update::{CachedCandidate, cached_candidate_from, due_candidate_at};

const INSTALLED: &str = "1111111111111111111111111111111111111111";
const CANDIDATE: &str = "2222222222222222222222222222222222222222";

fn revision(value: &str) -> GitRevision {
    GitRevision::try_new(value).unwrap()
}

fn install(root: &Path) -> CargoInstall {
    CargoInstall {
        executable: root.join("bin/ix"),
        root: root.to_owned(),
        revision: revision(INSTALLED),
    }
}

#[trace("FR-213-AC-5")]
#[test]
fn malformed_oversized_and_future_cache_states_are_unreadable_and_silent_automatically() {
    let directory = tempfile::tempdir().unwrap();
    let install = install(directory.path());
    let cache = CheckCache(directory.path().join("cache"));
    let path = cache.0.join("update-check.json");
    fs::create_dir_all(&cache.0).unwrap();

    let future = CheckRecord::new(install.revision.clone(), Some(revision(CANDIDATE)), 101);
    let cases = [
        b"not-json".to_vec(),
        vec![b' '; 4097],
        serde_json::to_vec(&future).unwrap(),
    ];
    for (index, bytes) in cases.into_iter().enumerate() {
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            cache.read(&install.revision, 100),
            Err(CacheError::Unreadable),
            "case {index}"
        );
        assert_eq!(
            cached_candidate_from(&cache, &install, Ok(100)),
            CachedCandidate::Unreadable,
            "case {index}"
        );

        let calls = Cell::new(0);
        assert_eq!(
            due_candidate_at(&cache, &install, 3600, Ok(100), |_| {
                calls.set(calls.get() + 1);
                Ok(revision(CANDIDATE))
            }),
            None,
            "case {index}"
        );
        assert_eq!(calls.get(), 0, "case {index} contacted the source");
        assert_eq!(
            fs::read(&path).unwrap(),
            if index == 2 {
                serde_json::to_vec(&future).unwrap()
            } else if index == 0 {
                b"not-json".to_vec()
            } else {
                vec![b' '; 4097]
            }
        );
    }
}

#[trace("FR-213-AC-6")]
#[test]
fn a_pre_epoch_clock_skips_source_calls_and_reports_unusable_time() {
    let directory = tempfile::tempdir().unwrap();
    let install = install(directory.path());
    let cache = CheckCache(directory.path().join("cache"));
    let before = cache.0.exists();

    assert_eq!(
        cached_candidate_from(&cache, &install, Err(ClockError::BeforeUnixEpoch)),
        CachedCandidate::ClockUnavailable
    );
    let calls = Cell::new(0);
    assert_eq!(
        due_candidate_at(
            &cache,
            &install,
            3600,
            Err(ClockError::BeforeUnixEpoch),
            |_| {
                calls.set(calls.get() + 1);
                Ok(revision(CANDIDATE))
            }
        ),
        None
    );
    assert_eq!(calls.get(), 0);
    assert_eq!(cache.0.exists(), before);
}
