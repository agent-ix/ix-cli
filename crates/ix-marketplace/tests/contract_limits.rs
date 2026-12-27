// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Production package and captured-tree ceilings with the rollback guard in force.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

#[path = "lifecycle/fixture.rs"]
#[allow(dead_code, reason = "only link capture is needed by this target")]
mod fixture;

use std::fs::{self, File};
use std::io::{self, Read};

use fixture::{Fixture, Manifest};
use ix_marketplace::lifecycle::{ArtifactLimits, LifecycleCode, ModuleCandidate, Uninterrupted};
use ix_trace_rs::trace;

#[test]
#[trace("FR-061-AC-4")]
fn exact_package_and_one_extra_transport_byte_are_distinguished_before_publication() {
    let fixture = Fixture::new();
    let limits = ArtifactLimits::default();
    assert_eq!(limits.package_bytes, 512 * 1024 * 1024);
    let path = fixture.root.with_file_name("candidate.tar");
    let manifest = serde_json::to_vec(&Manifest::command("tool")).unwrap();
    // Two 512-byte headers, one padded manifest block and the two end blocks.
    assert!(manifest.len() <= 512);
    let payload = limits.package_bytes - 5 * 512;
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    for (name, size, reader) in [
        (
            "manifest.json",
            u64::try_from(manifest.len()).unwrap(),
            &mut manifest.as_slice() as &mut dyn Read,
        ),
        ("payload.bin", payload, &mut io::repeat(0).take(payload)),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o400);
        header.set_size(size);
        archive.append_data(&mut header, name, reader).unwrap();
    }
    let file = archive.into_inner().unwrap();
    assert_eq!(file.metadata().unwrap().len(), limits.package_bytes);
    let stage = tempfile::tempdir().unwrap();
    {
        let candidate = ModuleCandidate::open(stage.path(), &path, limits).unwrap();
        assert_eq!(
            fs::read(candidate.content().join("manifest.json")).unwrap(),
            manifest
        );
        assert_eq!(
            candidate
                .content()
                .join("payload.bin")
                .metadata()
                .unwrap()
                .len(),
            payload
        );
    }
    file.set_len(limits.package_bytes + 1).unwrap();
    let error = ModuleCandidate::open(stage.path(), &path, limits)
        .err()
        .unwrap();
    assert_eq!(error.code(), LifecycleCode::ArtifactLimitExceeded);
    assert!(fs::read_dir(stage.path()).unwrap().next().is_none());
    assert!(fs::read_dir(&fixture.root).unwrap().next().is_none());
}

#[test]
#[trace("FR-061-AC-4", "FR-118-AC-1")]
fn one_file_can_use_the_whole_limit_that_the_other_files_leave() {
    let site = Fixture::new();
    let installer = site.installer();
    let source = site.link_dir("member");
    let others: u64 = ["manifest.json", "payload.txt", fixture::ENTRYPOINT]
        .map(|name| source.join(name).metadata().unwrap().len())
        .iter()
        .sum();
    let member = ArtifactLimits::default().expanded_bytes - others;
    let file = File::create(source.join("member.dat")).unwrap();
    file.set_len(member).unwrap();
    let captured = installer.capture_link(&source, &Uninterrupted).unwrap();
    let admitted = captured.captured_content().join("member.dat");
    assert_eq!(fs::metadata(&admitted).unwrap().len(), member);
    file.set_len(member + 1).unwrap();
    let failure = installer
        .capture_link(&source, &Uninterrupted)
        .err()
        .unwrap();
    assert_eq!(failure.code(), LifecycleCode::ArtifactLimitExceeded);
    assert_eq!(fs::metadata(admitted).unwrap().len(), member);
    assert!(installer.list().unwrap().is_empty());
    assert!(!source.join(fixture::STARTED).exists());
}

#[test]
#[trace("FR-061-AC-4", "FR-118-AC-1")]
fn captured_links_bound_expanded_bytes_and_entry_count_independently() {
    let limits = ArtifactLimits::default();
    assert_eq!(
        (limits.expanded_bytes, limits.entries),
        (512 * 1024 * 1024, 16_384)
    );
    for expanded in [true, false] {
        let fixture = Fixture::new();
        let installer = fixture.installer();
        let source = fixture.link_dir("boundary");
        let manifest = source.join("manifest.json").metadata().unwrap().len();
        let executable = source.join(fixture::ENTRYPOINT).metadata().unwrap().len();
        let payload = File::create(source.join("payload.txt")).unwrap();
        if expanded {
            // Each member is about half of the limit, so only their sum can pass it.
            let left = limits.expanded_bytes / 2 - manifest;
            let right = limits.expanded_bytes - manifest - executable - left;
            File::create(source.join("other.dat"))
                .unwrap()
                .set_len(left)
                .unwrap();
            payload.set_len(right).unwrap();
        } else {
            // manifest, payload, bin and its entrypoint count towards the same limit.
            for index in 4..limits.entries {
                File::create(source.join(format!("part-{index}"))).unwrap();
            }
        }
        let accepted = installer.capture_link(&source, &Uninterrupted).unwrap();
        assert_eq!(
            fs::read(accepted.captured_content().join("manifest.json")).unwrap(),
            fs::read(source.join("manifest.json")).unwrap()
        );
        drop(accepted);
        if expanded {
            payload
                .set_len(payload.metadata().unwrap().len() + 1)
                .unwrap();
        } else {
            File::create(source.join("overflow")).unwrap();
        }
        let refused = installer
            .capture_link(&source, &Uninterrupted)
            .err()
            .unwrap();
        assert_eq!(refused.code(), LifecycleCode::ArtifactLimitExceeded);
        assert!(installer.list().unwrap().is_empty());
        assert!(!source.join(fixture::STARTED).exists());
    }
}
