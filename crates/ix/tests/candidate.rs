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
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use flate2::read::GzDecoder;
use ix_trace_rs::trace;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

#[path = "support/approval.rs"]
mod approval;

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
        self.script(name, revision, state, "");
    }

    /// Write a host that runs `prelude` before anything else.
    fn script(&self, name: &str, revision: &str, state: &str, prelude: &str) {
        let source = self.path("script");
        fs::write(
            &source,
            format!(
                "#!/bin/sh\n{prelude}\nif [ \"$1\" = version ]; then\n  echo '{{\"version\":\"0.1.0\",\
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
        self.pack_with(binary, "previous", out, &[])
    }

    fn pack_with(&self, binary: &str, previous: &str, out: &str, more: &[&str]) -> Output {
        let paths = [self.path(binary), self.path(previous), self.path(out)];
        let [binary, previous, out] = &paths;
        let mut args: Vec<std::ffi::OsString> = [
            "pack".as_ref(),
            "--binary".as_ref(),
            binary.as_os_str(),
            "--previous".as_ref(),
            previous.as_os_str(),
            "--source".as_ref(),
            REPOSITORY.as_ref(),
            "--out".as_ref(),
            out.as_os_str(),
        ]
        .map(Into::into)
        .to_vec();
        args.extend(more.iter().map(Into::into));
        tool(
            &args
                .iter()
                .map(std::ffi::OsString::as_os_str)
                .collect::<Vec<_>>(),
        )
    }

    fn verify(&self) -> Output {
        self.verify_with("previous")
    }

    fn verify_with(&self, previous: &str) -> Output {
        let modules = Path::new(IX).with_file_name("examples");
        tool(&[
            "verify".as_ref(),
            "--candidate".as_ref(),
            self.path("out").as_os_str(),
            "--previous".as_ref(),
            self.path(previous).as_os_str(),
            "--modules".as_ref(),
            modules.as_os_str(),
            "--source".as_ref(),
            REPOSITORY.as_ref(),
            "--legacy".as_ref(),
            self.path(previous).as_os_str(),
        ])
    }

    /// Roll back with an empty `PATH`, so that no probe can reach a real cluster.
    fn rollback(&self, install: &str, previous: &str) -> Output {
        self.rollback_in(install, previous, "state")
    }

    fn rollback_in(&self, install: &str, previous: &str, root: &str) -> Output {
        Command::new(tool_path())
            .env_clear()
            .env("PATH", self.path("no-programs"))
            .env("HOME", self.0.path())
            .current_dir(self.0.path())
            .args(["rollback", "--candidate"])
            .arg(self.path("out"))
            .arg("--install")
            .arg(self.path(install))
            .arg("--previous")
            .arg(self.path(previous))
            .arg("--config-root")
            .arg(self.path(root))
            .output()
            .unwrap()
    }

    fn record(&self) -> Value {
        json(&self.path("out/candidate.json"))
    }
}

fn tool_path() -> PathBuf {
    let tool = Path::new(IX)
        .with_file_name("examples")
        .join("release-candidate");
    assert!(
        tool.exists(),
        "run `cargo test -p ix` without a test name to build {}",
        tool.display()
    );
    tool
}

fn tool(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(tool_path()).args(args).output().unwrap()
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

    let decision = ["--source-availability", "decision record 7"];
    success(&fixture.pack_with("candidate", "previous", "decided", &decision));
    let decided = json(&fixture.path("decided/candidate.json"));
    assert_eq!(
        text(&decided, "/publication/source_availability"),
        "decision record 7"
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
    let record = fixture.record();
    for pointer in ["/native/file", "/npm/file"] {
        let artifact = fixture.path("out").join(text(&record, pointer));
        let packed = fs::read(&artifact).unwrap();
        fs::write(&artifact, [&packed[..], b"changed"].concat()).unwrap();
        fs::write(fixture.path("out/verification.json"), "{}").unwrap();

        refused(&fixture.verify(), "digest_mismatch");
        assert!(!fixture.path("out/verification.json").exists(), "{pointer}");
        fs::write(&artifact, packed).unwrap();
    }
}

#[trace("FR-191-AC-3")]
#[test]
fn a_previous_binary_that_accepts_unknown_fields_fails_verification() {
    let fixture = Fixture::new();
    // Its configuration check accepts anything.
    let prelude = "case \" $* \" in *\" config doctor \"*) exit 0 ;; esac";
    fixture.script("lenient", PREVIOUS, "clean", prelude);
    success(&fixture.pack_with("candidate", "lenient", "out", &[]));

    let output = fixture.verify_with("lenient");
    refused(&output, "check_failed");
    assert!(String::from_utf8_lossy(&output.stderr).contains("did not refuse the rollback"));
    assert!(!fixture.path("out/verification.json").exists());
}

/// Create owner-only directories and write an owner-only file.
fn private(path: &Path, contents: &str) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path.parent().unwrap())
        .unwrap();
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// Install the flow module into the fixture's state, so that it holds module records.
fn link_module(fixture: &Fixture) {
    let module = fixture.path("module");
    fs::create_dir_all(module.join("bin")).unwrap();
    let source = Path::new(REPOSITORY).join("crates/ix-flow-adapter/module/ix-module.toml");
    fs::copy(source, module.join("ix-module.toml")).unwrap();
    let built = Path::new(IX).with_file_name("examples");
    let stripped = Command::new("strip")
        .arg("-o")
        .arg(module.join("bin/ix-flow-adapter"))
        .arg(built.join("packaged-ix-flow-adapter"))
        .status();
    assert!(stripped.unwrap().success());
    let mut link = Command::new(IX);
    link.env_clear()
        .env("HOME", fixture.0.path())
        .env("TMPDIR", fixture.0.path())
        .current_dir(fixture.0.path())
        .arg("--config-root")
        .arg(fixture.path("state"))
        .arg("link")
        .arg(module);
    success(&approval::answer(link, "y"));
}

fn files_named(directory: &Path, name: &str, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).unwrap().map(Result::unwrap) {
        if entry.file_type().unwrap().is_dir() {
            files_named(&entry.path(), name, found);
        } else if entry.file_name() == name {
            found.push(entry.path());
        }
    }
}

#[trace("FR-192-AC-1", "FR-192-AC-2", "FR-192-AC-3")]
#[test]
fn rollback_replaces_only_the_candidate_and_only_with_readable_state() {
    let fixture = Fixture::new();
    success(&fixture.pack("candidate", "out"));
    fixture.host("installed", REVISION, "clean");
    fixture.host("other", &"b".repeat(40), "clean");
    private(&fixture.path("state/config.yaml"), "theme: dark\n");
    let candidate = sha256(&fixture.path("candidate"));
    let unchanged = |output: &Output, code: &str| {
        refused(output, code);
        assert_eq!(sha256(&fixture.path("installed")), candidate);
    };

    for (file, contents, command) in [
        (
            "config.yaml",
            "fieldFromANewerRelease: 1\n",
            "`ix config doctor`",
        ),
        ("marketplace/sources.json", "{}", "`ix marketplace list`"),
        ("elements-taps.yaml", "newer", "`ix elements tap list`"),
        (
            "tunnel/state.json",
            "{\"version\":99}",
            "`ix tunnel status`",
        ),
    ] {
        let path = fixture.path("state").join(file);
        private(&path, contents);
        let output = fixture.rollback("installed", "previous");
        unchanged(&output, "incompatible_state");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(command), "{file}: {stderr}");
        assert_eq!(fs::read_to_string(&path).unwrap(), contents, "{file}");
        fs::remove_file(path).unwrap();
    }

    link_module(&fixture);
    let mut records = Vec::new();
    files_named(
        &fixture.path("state/module-lifecycle"),
        "current.json",
        &mut records,
    );
    let [current] = records.as_slice() else {
        panic!("{records:?}");
    };
    let recorded = fs::read(current).unwrap();
    fs::write(current, "newer").unwrap();
    let output = fixture.rollback("installed", "previous");
    unchanged(&output, "incompatible_state");
    assert!(String::from_utf8_lossy(&output.stderr).contains("`ix modules"));
    assert_eq!(fs::read(current).unwrap(), b"newer");
    fs::write(current, recorded).unwrap();

    refused(&fixture.rollback("previous", "previous"), "not_candidate");
    unchanged(
        &fixture.rollback("installed", "candidate"),
        "wrong_previous",
    );
    unchanged(&fixture.rollback("installed", "other"), "wrong_previous");
    unchanged(
        &fixture.rollback_in("installed", "previous", "mistyped"),
        "no_config_root",
    );
    fs::write(fixture.path("a-file"), "").unwrap();
    unchanged(
        &fixture.rollback_in("installed", "previous", "a-file"),
        "no_config_root",
    );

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
