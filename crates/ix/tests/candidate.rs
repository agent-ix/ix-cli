// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The release candidate tool against the built host (FR-190 through FR-192).
//!
//! `cargo test -p ix` builds the tool and the module executables as examples. The tests
//! need Linux, `git`, `npm` and `strip`. A test build can come from a modified tree, so
//! each `ix` here is a fixture that reports a clean revision and otherwise runs the built
//! host.
#![cfg(target_os = "linux")]
#![allow(clippy::panic, clippy::unwrap_used)]

use std::fs::{self, File};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use flate2::read::GzDecoder;
use ix_trace_rs::trace;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const IX: &str = env!("CARGO_BIN_EXE_ix");
const REVISION: &str = env!("IX_SOURCE_REVISION");
const PREVIOUS: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        fixture.host("candidate", REVISION, "clean");
        // As an older `cargo install` build reports itself.
        fixture.host("previous", PREVIOUS, "dirty");
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Write an `ix` that reports `revision` and runs the built host otherwise.
    fn host(&self, name: &str, revision: &str, state: &str) {
        let source = self.path("script");
        fs::write(
            &source,
            format!(
                "#!/bin/sh\nif [ \"$1\" = version ]; then\n  echo '{{\"version\":\"0.1.0\",\
                 \"revision\":\"{revision}\",\"source_state\":\"{state}\"}}'\nelse\n  \
                 exec '{IX}' \"$@\"\nfi\n"
            ),
        )
        .unwrap();
        // A child writes the executable, so that no test thread holds it open for writing.
        let installed = Command::new("install")
            .args(["-m", "755"])
            .arg(&source)
            .arg(self.path(name))
            .status();
        assert!(installed.unwrap().success());
    }

    fn pack(&self, binary: &str, out: &str) -> Output {
        tool(&[
            "pack".as_ref(),
            "--binary".as_ref(),
            self.path(binary).as_os_str(),
            "--previous".as_ref(),
            self.path("previous").as_os_str(),
            "--source".as_ref(),
            REPOSITORY.as_ref(),
            "--out".as_ref(),
            self.path(out).as_os_str(),
        ])
    }

    fn verify(&self) -> Output {
        let modules = Path::new(IX).with_file_name("examples");
        tool(&[
            "verify".as_ref(),
            "--candidate".as_ref(),
            self.path("out").as_os_str(),
            "--previous".as_ref(),
            self.path("previous").as_os_str(),
            "--modules".as_ref(),
            modules.as_os_str(),
            "--source".as_ref(),
            REPOSITORY.as_ref(),
            "--legacy".as_ref(),
            self.path("previous").as_os_str(),
        ])
    }

    fn rollback(&self, install: &str, previous: &str) -> Output {
        tool(&[
            "rollback".as_ref(),
            "--candidate".as_ref(),
            self.path("out").as_os_str(),
            "--install".as_ref(),
            self.path(install).as_os_str(),
            "--previous".as_ref(),
            self.path(previous).as_os_str(),
            "--config-root".as_ref(),
            self.path("state").as_os_str(),
        ])
    }

    fn record(&self) -> Value {
        json(&self.path("out/candidate.json"))
    }
}

fn tool(args: &[&std::ffi::OsStr]) -> Output {
    let tool = Path::new(IX)
        .with_file_name("examples")
        .join("release-candidate");
    assert!(
        tool.exists(),
        "run `cargo test -p ix` without a test name to build {}",
        tool.display()
    );
    Command::new(tool).args(args).output().unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn refused(output: &Output, code: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "expected {code}");
    assert!(stderr.starts_with(&format!("{code}: ")), "{stderr}");
}

fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap()
}

fn sha256(path: &Path) -> String {
    hex::encode(Sha256::digest(fs::read(path).unwrap()))
}

fn entry(archive: &Path, name: &str) -> Vec<u8> {
    let mut archive = tar::Archive::new(GzDecoder::new(File::open(archive).unwrap()));
    let mut entry = archive
        .entries()
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.path().unwrap() == Path::new(name))
        .unwrap();
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).unwrap();
    bytes
}

#[trace("FR-190-AC-1", "FR-190-AC-2", "FR-190-AC-3")]
#[test]
fn one_binary_is_packed_into_both_candidates() {
    let fixture = Fixture::new();
    success(&fixture.pack("candidate", "out"));
    let record = fixture.record();
    let binary = fs::read(fixture.path("candidate")).unwrap();
    let native = fixture.path("out").join(text(&record, "/native/file"));
    let npm = fixture.path("out").join(text(&record, "/npm/file"));

    let stem = text(&record, "/native/file").trim_end_matches(".tar.gz");
    assert_eq!(entry(&native, &format!("{stem}/ix")), binary);
    assert_eq!(entry(&npm, "package/bin/ix"), binary);
    assert_eq!(
        text(&record, "/binary_sha256"),
        sha256(&fixture.path("candidate"))
    );
    assert_eq!(text(&record, "/native/sha256"), sha256(&native));
    assert_eq!(text(&record, "/npm/sha256"), sha256(&npm));

    let lock = Command::new("git")
        .args(["-C", REPOSITORY, "show", &format!("{REVISION}:Cargo.lock")])
        .output()
        .unwrap();
    assert_eq!(
        text(&record, "/source/cargo_lock_sha256"),
        hex::encode(Sha256::digest(lock.stdout))
    );
    let dependencies = record.pointer("/source/git_dependencies").unwrap();
    assert!(dependencies.to_string().contains("agent-ix/ix-module"));
    for (pointer, expected) in [
        ("/license", "AGPL-3.0-or-later"),
        ("/source/revision", REVISION),
        ("/previous/revision", PREVIOUS),
        ("/previous/version", "0.1.0"),
        (
            "/previous/binary_sha256",
            &sha256(&fixture.path("previous")),
        ),
        ("/publication/state", "private-staging"),
    ] {
        assert_eq!(text(&record, pointer), expected, "{pointer}");
    }
    assert_eq!(
        record.pointer("/publication/source_availability"),
        Some(&Value::Null)
    );

    let package: Value = serde_json::from_slice(&entry(&npm, "package/package.json")).unwrap();
    assert_eq!(package.get("private"), Some(&Value::Bool(true)));
    assert_eq!(package.get("scripts"), None);
    assert_eq!(
        package.pointer("/os/0").and_then(Value::as_str),
        Some("linux")
    );
    assert!(package.pointer("/cpu/0").is_some());
    assert!(text(&package, "/name").starts_with("@agent-ix/ix-native-linux-"));
}

#[trace("FR-190-AC-4")]
#[test]
fn packing_refuses_unprovable_inputs_and_an_existing_directory() {
    let fixture = Fixture::new();
    fixture.host("modified", REVISION, "dirty");
    fixture.host("unknown", &"b".repeat(40), "clean");
    for (binary, code) in [
        ("modified", "source_not_clean"),
        ("unknown", "unknown_revision"),
    ] {
        refused(&fixture.pack(binary, "out"), code);
        assert!(!fixture.path("out").exists(), "{binary}");
    }
    fixture.host("previous", REVISION, "clean");
    refused(&fixture.pack("candidate", "out"), "previous_is_candidate");
    assert!(!fixture.path("out").exists());
    fixture.host("previous", PREVIOUS, "clean");
    fs::create_dir(fixture.path("out")).unwrap();
    refused(&fixture.pack("candidate", "out"), "staging_exists");
    assert_eq!(fs::read_dir(fixture.path("out")).unwrap().count(), 0);
}

#[trace(
    "FR-191-AC-1",
    "FR-191-AC-2",
    "FR-191-AC-3",
    "FR-192-AC-1",
    "FR-057-AC-2"
)]
#[test]
fn a_staged_candidate_installs_activates_and_rolls_back() {
    let fixture = Fixture::new();
    success(&fixture.pack("candidate", "out"));
    success(&fixture.verify());

    let report = json(&fixture.path("out/verification.json"));
    let names = |pointer: &str| -> Vec<String> {
        serde_json::from_value(report.pointer(pointer).unwrap().clone()).unwrap()
    };
    let mut expected = names("/base_inventory");
    for root in ["login", "logout", "whoami", "flow"] {
        assert!(!expected.iter().any(|name| name == root), "{root}");
        expected.push(root.to_owned());
    }
    expected.sort();
    assert_eq!(names("/activated_inventory"), expected);
    assert_eq!(
        text(&report, "/binary_sha256"),
        sha256(&fixture.path("candidate"))
    );
}

#[trace("FR-191-AC-4")]
#[test]
fn a_changed_artifact_is_refused_without_a_report() {
    let fixture = Fixture::new();
    success(&fixture.pack("candidate", "out"));
    fs::write(fixture.path("out/verification.json"), "{}").unwrap();
    let native = fixture.record();
    let native = fixture.path("out").join(text(&native, "/native/file"));
    fs::write(native, "changed").unwrap();

    refused(&fixture.verify(), "digest_mismatch");
    assert!(!fixture.path("out/verification.json").exists());
}

#[trace("FR-192-AC-1", "FR-192-AC-2", "FR-192-AC-3")]
#[test]
fn rollback_replaces_only_the_candidate_and_only_with_readable_state() {
    let fixture = Fixture::new();
    success(&fixture.pack("candidate", "out"));
    fixture.host("installed", REVISION, "clean");
    fixture.host("other", &"b".repeat(40), "clean");
    fs::create_dir(fixture.path("state")).unwrap();
    let config = fixture.path("state/config.yaml");
    let candidate = sha256(&fixture.path("candidate"));

    // The host refuses a configuration that others can read.
    fs::write(&config, "").unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&config, "fieldFromANewerRelease: 1\n").unwrap();
    let output = fixture.rollback("installed", "previous");
    refused(&output, "incompatible_state");
    assert!(String::from_utf8_lossy(&output.stderr).contains("fieldFromANewerRelease"));
    assert_eq!(sha256(&fixture.path("installed")), candidate);
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        "fieldFromANewerRelease: 1\n"
    );

    fs::write(&config, "theme: dark\n").unwrap();
    refused(&fixture.rollback("previous", "previous"), "not_candidate");
    refused(
        &fixture.rollback("installed", "candidate"),
        "wrong_previous",
    );
    refused(&fixture.rollback("installed", "other"), "wrong_previous");
    assert_eq!(sha256(&fixture.path("installed")), candidate);

    success(&fixture.rollback("installed", "previous"));
    assert_eq!(
        sha256(&fixture.path("installed")),
        sha256(&fixture.path("previous"))
    );
    let left: Vec<_> = fs::read_dir(fixture.0.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with(".ix-rollback-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}
