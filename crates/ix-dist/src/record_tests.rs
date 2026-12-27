// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Hostile record paths and aggregate archive bounds are refused before publication.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;

use ix_trace_rs::trace;
use tempfile::tempdir;

use super::{Artifact, Inputs, Inventory, Record, checked_total};
use crate::{Code, MAX_ARCHIVE_TOTAL};

fn record(archive_file: &str) -> Record {
    Record {
        version: "1.0.0".into(),
        revision: "a".repeat(40),
        target: "aarch64-apple-darwin".into(),
        license: "AGPL-3.0-or-later".into(),
        inputs: Inputs {
            cargo_lock_sha256: "b".repeat(64),
            git_sources: Vec::new(),
        },
        binary_sha256: "c".repeat(64),
        archive: Artifact {
            file: archive_file.into(),
            sha256: "d".repeat(64),
        },
        catalog: Vec::new(),
        glibc: None,
        state_formats: BTreeMap::new(),
        inventory: Inventory {
            standard: Vec::new(),
            optional: Vec::new(),
        },
    }
}

#[trace("FR-214-AC-3", "FR-214-AC-8")]
#[test]
fn archive_record_cannot_read_a_sibling_path() -> crate::Result<()> {
    let root = tempdir().map_err(crate::Error::storage(std::path::Path::new(".")))?;
    let candidate = root.path().join("candidate");
    fs::create_dir(&candidate).map_err(crate::Error::storage(&candidate))?;
    let outside = root.path().join("outside.tar.gz");
    fs::write(&outside, b"owned by the fixture").map_err(crate::Error::storage(&outside))?;
    let before = fs::read(&outside).map_err(crate::Error::storage(&outside))?;

    let error = record("../outside.tar.gz")
        .contents(&candidate)
        .err()
        .expect("record archive path traversal must be refused");

    assert_eq!(error.code(), Code::Mismatch);
    assert_eq!(
        fs::read(&outside).map_err(crate::Error::storage(&outside))?,
        before
    );
    Ok(())
}

#[trace("FR-214-AC-3", "FR-214-AC-8")]
#[test]
fn catalog_record_cannot_name_a_sibling_path() -> crate::Result<()> {
    let root = tempdir().map_err(crate::Error::storage(std::path::Path::new(".")))?;
    let candidate = root.path().join("candidate");
    fs::create_dir(&candidate).map_err(crate::Error::storage(&candidate))?;
    let outside = root.path().join("outside-sentinel");
    fs::write(&outside, b"owned by the fixture").map_err(crate::Error::storage(&outside))?;
    let before = fs::read(&outside).map_err(crate::Error::storage(&outside))?;
    let mut record = record("archive.tar.gz");
    record.catalog.push(Artifact {
        file: "../outside-sentinel".into(),
        sha256: "e".repeat(64),
    });

    let error = record
        .contents(&candidate)
        .err()
        .expect("catalog path traversal must be refused");

    assert_eq!(error.code(), Code::Mismatch);
    assert_eq!(
        fs::read(&outside).map_err(crate::Error::storage(&outside))?,
        before
    );
    Ok(())
}

#[trace("FR-214-AC-3", "FR-214-AC-8")]
#[test]
fn archive_record_cannot_follow_a_symlink_outside_the_candidate() -> crate::Result<()> {
    let root = tempdir().map_err(crate::Error::storage(std::path::Path::new(".")))?;
    let candidate = root.path().join("candidate");
    fs::create_dir(&candidate).map_err(crate::Error::storage(&candidate))?;
    let outside = root.path().join("outside.tar.gz");
    fs::write(&outside, b"owned by the fixture").map_err(crate::Error::storage(&outside))?;
    let archive = candidate.join("archive.tar.gz");
    symlink(&outside, &archive).map_err(crate::Error::storage(&archive))?;
    let before = fs::read(&outside).map_err(crate::Error::storage(&outside))?;

    let error = record("archive.tar.gz")
        .contents(&candidate)
        .err()
        .expect("a symlink archive must be refused");

    assert_eq!(error.code(), Code::Mismatch);
    assert_eq!(
        fs::read(&outside).map_err(crate::Error::storage(&outside))?,
        before
    );
    Ok(())
}

#[trace("FR-214-AC-3", "FR-214-AC-8")]
#[test]
fn archive_total_bound_rejects_overflow_and_accepts_the_limit() -> crate::Result<()> {
    assert_eq!(checked_total(MAX_ARCHIVE_TOTAL - 2, 2)?, MAX_ARCHIVE_TOTAL);
    assert!(checked_total(MAX_ARCHIVE_TOTAL - 2, 3).is_err());
    assert!(checked_total(u64::MAX, 1).is_err());
    Ok(())
}
