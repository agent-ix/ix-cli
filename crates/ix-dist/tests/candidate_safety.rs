// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Hostile candidate packages stay within a disposable installation root.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use ix_dist::{Artifact, Code, Inputs, Inventory, Record, install};
use ix_trace_rs::trace;
use sha2::{Digest as _, Sha256};
use tar::{Archive, Builder, EntryType, Header};
use tempfile::TempDir;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const HOST_TARGET: &str = "x86_64-unknown-linux-gnu";
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const HOST_TARGET: &str = "aarch64-unknown-linux-gnu";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const HOST_TARGET: &str = "aarch64-apple-darwin";
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const HOST_TARGET: &str = "x86_64-apple-darwin";

const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
const LATER_REVISION: &str = "1123456789abcdef0123456789abcdef01234567";
const INDEX: &[u8] = br#"{"schema_version":1,"publisher":"agent-ix","entries":[]}"#;

struct Fixture {
    sandbox: TempDir,
    candidate: PathBuf,
    outside: PathBuf,
    record: Record,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_revision(REVISION, true)
    }

    fn clean(revision: &str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_revision(revision, false)
    }

    fn with_revision(
        revision: &str,
        hostile_members: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let sandbox = tempfile::tempdir()?;
        let outside = sandbox.path().join("outside-sentinel");
        fs::write(&outside, b"outside data owned by the fixture")?;
        let binary = rust_host(sandbox.path(), revision)?;
        let candidate = sandbox.path().join("candidate");
        fs::create_dir(&candidate)?;
        let record = write_candidate(&candidate, &binary, revision, hostile_members)?;
        Ok(Self {
            sandbox,
            candidate,
            outside,
            record,
        })
    }

    fn sentinel(&self) -> Result<Vec<u8>, std::io::Error> {
        fs::read(&self.outside)
    }

    fn root(&self, name: &str) -> PathBuf {
        self.sandbox.path().join(name)
    }

    fn save_record(&self, record: &Record) -> Result<(), std::io::Error> {
        fs::write(
            self.candidate
                .join(format!("ix-standard-1.0.0-{HOST_TARGET}.json")),
            serde_json::to_vec(record).expect("serialize candidate record"),
        )
    }
}

fn rust_host(directory: &Path, revision: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let source = directory.join("host.rs");
    let binary = directory.join("host");
    let source_text = format!(
        r##"fn main() {{
            if std::env::args().skip(1).eq(["version", "--json"]) {{
                println!("{{}}", r#"{{"version":"1.0.0","revision":"{revision}","source_state":"clean","state_formats":{{"module-generations":1}}}}"#);
            }}
        }}"##
    );
    fs::write(&source, source_text)?;
    let output = Command::new("rustc")
        .args(["--edition=2024"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .output()?;
    assert!(output.status.success(), "rustc fixture: {output:?}");
    Ok(binary)
}

fn append_bytes(
    archive: &mut Builder<GzEncoder<Vec<u8>>>,
    name: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut header = Header::new_ustar();
    header.set_path(name)?;
    header.set_size(bytes.len().try_into()?);
    header.set_mode(mode);
    header.set_cksum();
    archive.append(&header, bytes)?;
    Ok(())
}

fn set_tar_field(
    header: &mut Header,
    range: std::ops::Range<usize>,
    value: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let field = header
        .as_mut_bytes()
        .get_mut(range)
        .ok_or("the range is outside the header")?;
    field.fill(0);
    field
        .get_mut(..value.len())
        .ok_or("the value exceeds its field")?
        .copy_from_slice(value.as_bytes());
    Ok(())
}

fn append_hostile_file(
    archive: &mut Builder<GzEncoder<Vec<u8>>>,
    name: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut header = Header::new_ustar();
    header.set_size(bytes.len().try_into()?);
    header.set_mode(0o600);
    set_tar_field(&mut header, 0..100, name)?;
    header.set_cksum();
    archive.append(&header, bytes)?;
    Ok(())
}

fn append_hostile_link(
    archive: &mut Builder<GzEncoder<Vec<u8>>>,
    name: &str,
    target: &str,
    kind: EntryType,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut header = Header::new_ustar();
    header.set_entry_type(kind);
    header.set_size(0);
    header.set_mode(0o777);
    set_tar_field(&mut header, 0..100, name)?;
    set_tar_field(&mut header, 157..257, target)?;
    header.set_cksum();
    archive.append(&header, std::io::empty())?;
    Ok(())
}

fn write_candidate(
    directory: &Path,
    binary: &Path,
    revision: &str,
    hostile_members: bool,
) -> Result<Record, Box<dyn std::error::Error>> {
    let binary_bytes = fs::read(binary)?;
    let index_sha = hex::encode(Sha256::digest(INDEX));
    let archive_file = format!("ix-standard-1.0.0-{HOST_TARGET}.tar.gz");
    let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    append_bytes(&mut archive, "ix", &binary_bytes, 0o755)?;
    append_bytes(&mut archive, "ix-catalog/ix-index.json", INDEX, 0o400)?;
    if hostile_members {
        append_hostile_file(&mut archive, "../outside-sentinel", b"overwrite attempt")?;
        append_hostile_link(
            &mut archive,
            "ix-catalog/escape",
            "../../../outside-sentinel",
            EntryType::Symlink,
        )?;
        append_hostile_link(
            &mut archive,
            "ix-catalog/alias",
            "../../../outside-sentinel",
            EntryType::Link,
        )?;
    }
    let compressed = archive.into_inner()?.finish()?;
    let archive_sha = hex::encode(Sha256::digest(&compressed));
    fs::write(directory.join(&archive_file), &compressed)?;

    let record = Record {
        version: "1.0.0".into(),
        revision: revision.into(),
        target: HOST_TARGET.into(),
        license: "AGPL-3.0-or-later".into(),
        inputs: Inputs {
            cargo_lock_sha256: "a".repeat(64),
            git_sources: Vec::new(),
        },
        binary_sha256: hex::encode(Sha256::digest(&binary_bytes)),
        archive: Artifact {
            file: archive_file,
            sha256: archive_sha,
        },
        catalog: vec![Artifact {
            file: "ix-index.json".into(),
            sha256: index_sha,
        }],
        glibc: cfg!(target_os = "linux").then(|| "2.17".into()),
        state_formats: BTreeMap::from([("module-generations".into(), 1)]),
        inventory: Inventory {
            standard: Vec::new(),
            optional: Vec::new(),
        },
    };
    fs::write(
        directory.join(format!("ix-standard-1.0.0-{HOST_TARGET}.json")),
        serde_json::to_vec(&record)?,
    )?;
    Ok(record)
}

fn seed_published_revision_without_selector(
    candidate: &Path,
    root: &Path,
    record: &Record,
) -> Result<(), Box<dyn std::error::Error>> {
    let revision = root.join("revisions").join(&record.revision);
    fs::create_dir_all(&revision)?;
    fs::create_dir_all(root.join("bin"))?;
    let archive_file = fs::File::open(candidate.join(&record.archive.file))?;
    Archive::new(GzDecoder::new(archive_file)).unpack(&revision)?;
    fs::write(revision.join("record.json"), serde_json::to_vec(record)?)?;
    Ok(())
}

/// Trace: FR-214-AC-3, FR-214-AC-8.
#[test]
#[trace("FR-214-AC-3", "FR-214-AC-8")]
fn traversal_symlink_and_hardlink_members_are_never_materialized()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let before = fixture.sentinel()?;
    let root = fixture.root("owned-install");

    let installed = install(&fixture.candidate, &root)?;

    assert_eq!(installed, fixture.record);
    assert_eq!(fs::read(&fixture.outside)?, before);
    assert!(!fixture.root("outside-sentinel").join("unexpected").exists());
    assert_eq!(
        fs::read_link(root.join("bin/ix"))?,
        Path::new("../revisions").join(REVISION).join("ix")
    );
    assert!(
        !root
            .join("revisions")
            .join(REVISION)
            .join("ix-catalog/escape")
            .exists()
    );
    assert!(
        !root
            .join("revisions")
            .join(REVISION)
            .join("ix-catalog/alias")
            .exists()
    );
    Ok(())
}

/// Trace: FR-214-AC-3, FR-214-AC-4, FR-214-AC-5.
#[test]
#[trace("FR-214-AC-3", "FR-214-AC-4", "FR-214-AC-5")]
fn an_orphaned_first_revision_recovers_on_same_or_later_candidate_retry()
-> Result<(), Box<dyn std::error::Error>> {
    let first = Fixture::clean(REVISION)?;
    let same_retry_root = first.root("same-retry");
    seed_published_revision_without_selector(&first.candidate, &same_retry_root, &first.record)?;
    assert!(!same_retry_root.join("bin/ix").exists());

    let recovered = install(&first.candidate, &same_retry_root)?;
    assert_eq!(recovered, first.record);
    assert_eq!(
        fs::read_link(same_retry_root.join("bin/ix"))?,
        Path::new("../revisions").join(REVISION).join("ix")
    );

    let later = Fixture::clean(LATER_REVISION)?;
    let later_retry_root = first.root("later-retry");
    seed_published_revision_without_selector(&first.candidate, &later_retry_root, &first.record)?;
    let installed = install(&later.candidate, &later_retry_root)?;
    assert_eq!(installed, later.record);
    assert_eq!(
        fs::read_link(later_retry_root.join("bin/ix"))?,
        Path::new("../revisions").join(LATER_REVISION).join("ix")
    );
    assert!(
        later_retry_root
            .join("revisions")
            .join(REVISION)
            .join("record.json")
            .is_file()
    );
    Ok(())
}

/// Trace: FR-214-AC-3, FR-214-AC-8.
#[test]
#[trace("FR-214-AC-3", "FR-214-AC-8")]
fn mismatched_digests_and_traversing_record_paths_leave_no_install_state()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let before = fixture.sentinel()?;
    let root = fixture.root("owned-install");

    let mut mismatch = fixture.record.clone();
    mismatch.archive.sha256 = "0".repeat(64);
    fixture.save_record(&mismatch)?;
    let error = install(&fixture.candidate, &root).expect_err("reject a changed archive digest");
    assert_eq!(error.code(), Code::Mismatch);
    assert!(!root.exists());

    fixture.save_record(&fixture.record)?;
    let mut traversal = fixture.record.clone();
    let Some(index) = traversal.catalog.first_mut() else {
        return Err("candidate fixture has no index record".into());
    };
    index.file = "../outside-sentinel".into();
    fixture.save_record(&traversal)?;
    let error = install(&fixture.candidate, &root).expect_err("reject a record path traversal");
    assert_eq!(error.code(), Code::Mismatch);
    assert!(!root.exists());
    assert_eq!(fs::read(&fixture.outside)?, before);
    Ok(())
}

/// Trace: FR-214-AC-3, FR-214-AC-8.
#[test]
#[trace("FR-214-AC-3", "FR-214-AC-8")]
fn a_symlinked_revisions_boundary_is_refused_without_touching_its_target()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let before = fixture.sentinel()?;
    let root = fixture.root("owned-install");
    fs::create_dir(&root)?;
    symlink(fixture.sandbox.path(), root.join("revisions"))?;

    let error = install(&fixture.candidate, &root).expect_err("reject a linked install boundary");

    assert_eq!(error.code(), Code::Storage);
    assert_eq!(fs::read(&fixture.outside)?, before);
    assert!(!fixture.sandbox.path().join(REVISION).exists());
    assert!(!root.join("bin").exists());
    Ok(())
}

/// Trace: FR-214-AC-3, FR-214-AC-8.
#[test]
#[trace("FR-214-AC-3", "FR-214-AC-8")]
fn selector_collision_keeps_the_existing_file_and_cleans_its_pending_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let before = fixture.sentinel()?;
    let root = fixture.root("owned-install");
    let bin = root.join("bin");
    fs::create_dir(&root)?;
    fs::write(&bin, b"owned collision sentinel")?;

    let error =
        install(&fixture.candidate, &root).expect_err("refuse a file at the selector directory");

    assert_eq!(error.code(), Code::Storage);
    assert_eq!(fs::read(&bin)?, b"owned collision sentinel");
    let revisions = root.join("revisions");
    assert_eq!(fs::read_dir(&revisions)?.count(), 0);
    assert_eq!(fs::read(&fixture.outside)?, before);
    Ok(())
}

/// Trace: FR-214-AC-3, FR-214-AC-8.
#[test]
#[trace("FR-214-AC-3", "FR-214-AC-8")]
fn concurrent_installs_leave_one_complete_selected_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let before = fixture.sentinel()?;
    let root = fixture.root("owned-install");
    let barrier = Arc::new(Barrier::new(2));
    let results = thread::scope(|scope| {
        let first_barrier = Arc::clone(&barrier);
        let first_candidate = &fixture.candidate;
        let first_root = &root;
        let first = scope.spawn(move || {
            first_barrier.wait();
            install(first_candidate, first_root)
        });
        let second_barrier = Arc::clone(&barrier);
        let second_candidate = &fixture.candidate;
        let second_root = &root;
        let second = scope.spawn(move || {
            second_barrier.wait();
            install(second_candidate, second_root)
        });
        [
            first.join().expect("first install thread"),
            second.join().expect("second install thread"),
        ]
    });

    assert!(
        results.iter().any(Result::is_ok),
        "at least one install activates"
    );
    assert_eq!(
        fs::read_link(root.join("bin/ix"))?,
        Path::new("../revisions").join(REVISION).join("ix")
    );
    assert!(
        root.join("revisions")
            .join(REVISION)
            .join("record.json")
            .is_file()
    );
    assert_eq!(fs::read(&fixture.outside)?, before);
    Ok(())
}
