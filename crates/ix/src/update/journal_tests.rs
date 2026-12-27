// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Self-update recovery observes durable state without invoking Cargo.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use ix_marketplace::GitRevision;
use ix_trace_rs::trace;

use super::{
    FORMAT, JOURNAL, Journal, JournalError, Phase, Recovery, Transaction, UpdateLock, inspect,
    recover,
};

const FORMER: &str = "1111111111111111111111111111111111111111";
const CANDIDATE: &str = "2222222222222222222222222222222222222222";

struct Fixture {
    directory: tempfile::TempDir,
    root: PathBuf,
    executable: PathBuf,
    former_binary: Vec<u8>,
    candidate_binary: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let executable = bin.join("ix");
        let former = binary(&root, FORMER);
        let candidate = binary(&root, CANDIDATE);
        let former_binary = fs::read(&former).unwrap();
        let candidate_binary = fs::read(&candidate).unwrap();
        fs::copy(&former, &executable).unwrap();
        write_receipt(&root, FORMER);
        Self {
            directory,
            root,
            executable,
            former_binary,
            candidate_binary,
        }
    }

    fn begin(&self) -> Transaction {
        Transaction::begin(&self.executable, &GitRevision::try_new(FORMER).unwrap()).unwrap()
    }

    fn journal(&self) -> PathBuf {
        self.executable.with_file_name(JOURNAL)
    }
}

fn binary(directory: &Path, revision: &str) -> PathBuf {
    let source = directory.join(format!("host-{revision}.rs"));
    let output = directory.join(format!("host-{revision}"));
    let source_text = format!(
        r##"fn main() {{
            if std::env::args().skip(1).eq(["version", "--json"]) {{
                println!("{{}}", r#"{{"version":"0.1.1","revision":"{revision}","source_state":"clean"}}"#);
            }}
        }}"##
    );
    fs::write(&source, source_text).unwrap();
    let result = Command::new("rustc")
        .args(["--edition=2024"])
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .output()
        .unwrap();
    assert!(result.status.success(), "rustc fixture: {result:?}");
    fs::set_permissions(&output, fs::Permissions::from_mode(0o755)).unwrap();
    output
}

fn write_receipt(root: &Path, revision: &str) {
    let text = format!(
        "[v1]\n\"ix 0.1.1 (git+{}#{revision})\" = [\"ix\"]\n",
        super::super::owner::REPOSITORY
    );
    fs::write(root.join(".crates.toml"), text).unwrap();
}

fn snapshot(fixture: &Fixture, copy: &Path) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    (
        fs::read(&fixture.executable).unwrap(),
        fs::read(copy).unwrap(),
        fs::read(fixture.journal()).unwrap(),
    )
}

#[trace("FR-213-AC-1")]
#[test]
fn doctor_inspection_reports_every_durable_phase_without_changing_files() {
    for phase in [
        Phase::PreparingCopy,
        Phase::Prepared,
        Phase::Installing,
        Phase::Verifying,
        Phase::Restoring,
        Phase::Cleaning,
    ] {
        let fixture = Fixture::new();
        let mut transaction = fixture.begin();
        transaction.set_phase(phase).unwrap();
        let copy = transaction.copy_path().to_owned();
        drop(transaction);
        let before = snapshot(&fixture, &copy);

        let status = inspect(&fixture.executable).unwrap().unwrap();

        assert_eq!(status.phase, phase);
        assert_eq!(status.copy, copy);
        assert!(!status.in_progress);
        assert_eq!(snapshot(&fixture, &status.copy), before);
        let _keep_directory_alive = &fixture.directory;
    }
}

#[trace("FR-213-AC-1")]
#[test]
fn killing_an_updater_process_in_each_durable_phase_preserves_inspectable_state() {
    const CHILD_PHASE: &str = "IX_TEST_UPDATE_INTERRUPT_PHASE";
    const CHILD_EXECUTABLE: &str = "IX_TEST_UPDATE_INTERRUPT_EXECUTABLE";
    const CHILD_READY: &str = "IX_TEST_UPDATE_INTERRUPT_READY";
    const FILTER: &str = "update::journal::tests::killing_an_updater_process_in_each_durable_phase_preserves_inspectable_state";

    if let Some(phase_name) = std::env::var_os(CHILD_PHASE) {
        let executable = PathBuf::from(std::env::var_os(CHILD_EXECUTABLE).unwrap());
        let ready = PathBuf::from(std::env::var_os(CHILD_READY).unwrap());
        let mut transaction =
            Transaction::begin(&executable, &GitRevision::try_new(FORMER).unwrap()).unwrap();
        let phase = phase_from_name(phase_name.to_str().unwrap());
        transaction.set_phase(phase).unwrap();
        fs::write(ready, b"ready").unwrap();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }

    for phase in [
        Phase::PreparingCopy,
        Phase::Prepared,
        Phase::Installing,
        Phase::Verifying,
        Phase::Restoring,
        Phase::Cleaning,
    ] {
        let fixture = Fixture::new();
        let ready = fixture.root.join("ready");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", FILTER, "--nocapture"])
            .env(CHILD_PHASE, phase.as_str())
            .env(CHILD_EXECUTABLE, &fixture.executable)
            .env(CHILD_READY, &ready)
            .spawn()
            .unwrap();
        // The child syncs several files first, which a busy disk can delay for seconds.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !ready.exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("updater child exited before {phase:?}: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ready.is_file(), "updater child did not reach {phase:?}");
        child.kill().unwrap();
        child.wait().unwrap();

        let status = inspect(&fixture.executable).unwrap().unwrap();
        assert_eq!(status.phase, phase);
        assert_eq!(
            fs::read(&fixture.executable).unwrap(),
            fixture.former_binary
        );
        assert_eq!(fs::read(&status.copy).unwrap(), fixture.former_binary);
        assert!(fixture.journal().is_file());
        assert!(!status.in_progress);
        let _keep_directory_alive = &fixture.directory;
    }
}

fn phase_from_name(name: &str) -> Phase {
    match name {
        "preparing_copy" => Phase::PreparingCopy,
        "prepared" => Phase::Prepared,
        "installing" => Phase::Installing,
        "verifying" => Phase::Verifying,
        "restoring" => Phase::Restoring,
        "cleaning" => Phase::Cleaning,
        _ => panic!("unknown test phase {name}"),
    }
}

#[trace("FR-213-AC-2")]
#[test]
fn verified_candidate_is_kept_and_cleanup_is_recovered_without_manager_calls() {
    let fixture = Fixture::new();
    let mut transaction = fixture.begin();
    let copy = transaction.copy_path().to_owned();
    transaction.set_phase(Phase::Verifying).unwrap();
    fs::write(&fixture.executable, &fixture.candidate_binary).unwrap();
    write_receipt(&fixture.root, CANDIDATE);
    drop(transaction);

    assert_eq!(
        recover(&fixture.executable).unwrap(),
        Some(Recovery::VerifiedCandidate)
    );
    assert_eq!(
        fs::read(&fixture.executable).unwrap(),
        fixture.candidate_binary
    );
    assert!(!copy.exists());
    assert!(!fixture.journal().exists());
}

#[trace("FR-213-AC-2", "FR-213-AC-7")]
#[test]
fn former_revision_after_manual_restore_cleans_the_recovery_copy() {
    let manual_restore = Fixture::new();
    let transaction = manual_restore.begin();
    let copy = transaction.copy_path().to_owned();
    fs::rename(&copy, &manual_restore.executable).unwrap();
    drop(transaction);

    assert_eq!(
        recover(&manual_restore.executable).unwrap(),
        Some(Recovery::FormerRevision)
    );
    assert!(!manual_restore.journal().exists());
}

#[trace("FR-213-AC-2")]
#[test]
fn candidate_without_matching_receipt_is_replaced_byte_for_byte() {
    let fixture = Fixture::new();
    let transaction = fixture.begin();
    let copy = transaction.copy_path().to_owned();
    fs::write(&fixture.executable, &fixture.candidate_binary).unwrap();
    fs::remove_file(fixture.root.join(".crates.toml")).unwrap();
    drop(transaction);

    assert_eq!(
        recover(&fixture.executable).unwrap(),
        Some(Recovery::RolledBack(GitRevision::try_new(FORMER).unwrap()))
    );
    assert_eq!(
        fs::read(&fixture.executable).unwrap(),
        fixture.former_binary
    );
    assert!(!copy.exists());
    assert!(!fixture.journal().exists());
    assert!(super::super::owner::read_receipt(&fixture.root).is_err());
}

#[trace("FR-213-AC-2")]
#[test]
fn an_executable_replaced_while_the_copy_was_prepared_is_kept() {
    let fixture = Fixture::new();
    let mut transaction = fixture.begin();
    let copy = transaction.copy_path().to_owned();
    transaction.set_phase(Phase::PreparingCopy).unwrap();
    fs::write(&copy, b"partial").unwrap();
    fs::write(&fixture.executable, &fixture.candidate_binary).unwrap();
    drop(transaction);

    assert_eq!(
        recover(&fixture.executable).unwrap(),
        Some(Recovery::Unchanged)
    );
    assert_eq!(
        fs::read(&fixture.executable).unwrap(),
        fixture.candidate_binary
    );
    assert!(!copy.exists());
    assert!(!fixture.journal().exists());
    assert_eq!(recover(&fixture.executable).unwrap(), None);
}

#[trace("FR-213-AC-2")]
#[test]
fn an_interrupted_cleanup_of_a_partial_copy_is_repeated_and_never_restores_it() {
    // Without its write permission the directory keeps the copy, so the cleanup stops
    // before its first removal. A copy that is gone stops it before the second one.
    for copy_removed in [false, true] {
        let fixture = Fixture::new();
        let mut transaction = fixture.begin();
        let copy = transaction.copy_path().to_owned();
        transaction.set_phase(Phase::PreparingCopy).unwrap();
        fs::write(&copy, b"partial").unwrap();
        fs::write(&fixture.executable, &fixture.candidate_binary).unwrap();
        drop(transaction);
        if copy_removed {
            fs::remove_file(&copy).unwrap();
        } else {
            let bin = fixture.executable.parent().unwrap();
            fs::set_permissions(bin, fs::Permissions::from_mode(0o555)).unwrap();
            let stopped = recover(&fixture.executable);
            fs::set_permissions(bin, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(stopped.is_err(), "this test needs a user without root");
        }
        let status = inspect(&fixture.executable).unwrap().unwrap();
        assert_eq!(status.phase, Phase::PreparingCopy);

        assert_eq!(
            recover(&fixture.executable).unwrap(),
            Some(Recovery::Unchanged)
        );
        assert_eq!(
            fs::read(&fixture.executable).unwrap(),
            fixture.candidate_binary
        );
        assert!(!copy.exists());
        assert!(!fixture.journal().exists());
    }
}

#[trace("FR-213-AC-2")]
#[test]
fn an_interrupted_final_cleanup_never_restores_its_copy() {
    let fixture = Fixture::new();
    let mut transaction = fixture.begin();
    let copy = transaction.copy_path().to_owned();
    transaction.set_phase(Phase::Cleaning).unwrap();
    fs::write(&copy, b"partial").unwrap();
    fs::write(&fixture.executable, &fixture.candidate_binary).unwrap();
    fs::remove_file(fixture.root.join(".crates.toml")).unwrap();
    drop(transaction);

    assert_eq!(
        recover(&fixture.executable).unwrap(),
        Some(Recovery::Finished)
    );
    assert_eq!(
        fs::read(&fixture.executable).unwrap(),
        fixture.candidate_binary
    );
    assert!(!copy.exists());
    assert!(!fixture.journal().exists());
}

#[trace("FR-213-AC-1")]
#[test]
fn failed_restore_leaves_the_journal_and_recovery_copy() {
    let fixture = Fixture::new();
    let mut transaction = fixture.begin();
    let copy = transaction.copy_path().to_owned();
    transaction.set_phase(Phase::Verifying).unwrap();
    fs::remove_file(&fixture.executable).unwrap();
    fs::create_dir(&fixture.executable).unwrap();

    assert!(transaction.restore().is_err());

    assert_eq!(fs::read(&copy).unwrap(), fixture.former_binary);
    let status = inspect(&fixture.executable).unwrap().unwrap();
    assert_eq!(status.phase, Phase::Restoring);
    assert_eq!(status.copy, copy);
    assert!(!status.in_progress);
    assert!(fixture.journal().is_file());
}

#[trace("FR-213-AC-3")]
#[test]
fn malformed_unknown_and_missing_copy_states_change_no_recovery_files() {
    for journal_bytes in [
        br#"not-json"#.to_vec(),
        serde_json::to_vec(&Journal {
            format: FORMAT + 1,
            phase: Phase::Prepared,
            executable: PathBuf::from("/fixture/bin/ix"),
            copy: PathBuf::from("/fixture/bin/.ix-previous-unknown"),
            former_revision: FORMER.into(),
        })
        .unwrap(),
    ] {
        let fixture = Fixture::new();
        let transaction = fixture.begin();
        let copy = transaction.copy_path().to_owned();
        drop(transaction);
        fs::write(fixture.journal(), journal_bytes).unwrap();
        let before = snapshot(&fixture, &copy);
        assert!(inspect(&fixture.executable).is_err());
        assert!(recover(&fixture.executable).is_err());
        assert_eq!(snapshot(&fixture, &copy), before);
    }

    let fixture = Fixture::new();
    let mut transaction = fixture.begin();
    let copy = transaction.copy_path().to_owned();
    transaction.set_phase(Phase::Installing).unwrap();
    fs::write(&fixture.executable, &fixture.candidate_binary).unwrap();
    fs::remove_file(&copy).unwrap();
    drop(transaction);
    let executable_before = fs::read(&fixture.executable).unwrap();
    let journal_before = fs::read(fixture.journal()).unwrap();

    assert!(
        matches!(recover(&fixture.executable), Err(JournalError::CopyMissing(path)) if path == copy)
    );
    assert_eq!(fs::read(&fixture.executable).unwrap(), executable_before);
    assert_eq!(fs::read(fixture.journal()).unwrap(), journal_before);
}

#[trace("FR-213-AC-4")]
#[test]
fn a_finished_updater_leaves_no_lock_in_a_copied_descriptor() {
    let fixture = Fixture::new();
    let lock = UpdateLock::acquire(&fixture.executable, true).unwrap();
    let copied = lock.file.try_clone().unwrap();
    assert!(matches!(
        UpdateLock::acquire(&fixture.executable, false),
        Err(JournalError::Busy)
    ));
    drop(lock);
    assert!(UpdateLock::acquire(&fixture.executable, false).is_ok());
    drop(copied);
}

#[trace("FR-213-AC-4")]
#[test]
fn a_second_updater_is_refused_while_the_first_holds_its_lock() {
    let fixture = Fixture::new();
    let transaction = fixture.begin();
    let copy = transaction.copy_path().to_owned();

    assert!(matches!(
        Transaction::begin(&fixture.executable, &GitRevision::try_new(FORMER).unwrap()),
        Err(JournalError::Busy)
    ));
    let status = inspect(&fixture.executable).unwrap().unwrap();
    assert!(status.in_progress);
    assert_eq!(status.copy, copy);
    assert!(!recover(&fixture.executable).is_ok());
}
