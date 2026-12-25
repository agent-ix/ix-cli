// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The build script's source stamp, built in a small package (FR-193).
//!
//! The package holds the host's own `build.rs` and depends on the `ix-cli-kit` that the
//! host locks, in two checkouts that share one build
//! directory. The tests need `git`.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ix_trace_rs::trace;
use serde_json::Value;
use tempfile::TempDir;

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn git(checkout: &Path, args: &[&str]) -> String {
    run(Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@invalid"))
}

/// The source directory of the `ix-cli-kit` that the host locks.
fn kit() -> PathBuf {
    let metadata = run(Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked", "--offline"])
        .current_dir(REPOSITORY));
    let metadata: Value = serde_json::from_str(&metadata).unwrap();
    let manifest = metadata
        .pointer("/packages")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .find(|package| package.get("name").and_then(Value::as_str) == Some("ix-cli-kit"))
        .and_then(|package| package.get("manifest_path")?.as_str())
        .unwrap();
    Path::new(manifest).parent().unwrap().to_owned()
}

/// A workspace whose one package prints its stamp.
fn source(root: &Path) {
    let package = root.join("crates/ix");
    fs::create_dir_all(package.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/ix\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    // Keeps dependency resolution on the versions the host already has.
    fs::copy(
        Path::new(REPOSITORY).join("Cargo.lock"),
        root.join("Cargo.lock"),
    )
    .unwrap();
    fs::write(root.join(".gitignore"), "Cargo.lock\n").unwrap();
    fs::write(
        package.join("Cargo.toml"),
        format!(
            "[package]\nname = \"stamped\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [build-dependencies]\nix-cli-kit = {{ path = '{}' }}\n",
            kit().display()
        ),
    )
    .unwrap();
    fs::write(
        package.join("src/main.rs"),
        "fn main() {\n    println!(\"{} {}\", env!(\"IX_SOURCE_REVISION\"), \
         env!(\"IX_SOURCE_STATE\"));\n}\n",
    )
    .unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs"),
        package.join("build.rs"),
    )
    .unwrap();
    // Makes two commits differ.
    fs::write(root.join("name"), root.display().to_string()).unwrap();
}

/// Commit a source tree as a new checkout and return its revision.
fn commit(root: &Path) -> String {
    git(root, &["init", "--quiet"]);
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", "fixture"]);
    git(root, &["rev-parse", "HEAD"])
}

/// Build a checkout into `target` and return what its binary reports.
fn stamp(checkout: &Path, target: &Path) -> String {
    run(Command::new(env!("CARGO"))
        .args(["build", "--offline", "--quiet"])
        .current_dir(checkout)
        .env("CARGO_TARGET_DIR", target));
    let binary: PathBuf = ["debug", "stamped"].iter().collect();
    run(&mut Command::new(target.join(binary)))
}

fn paths<const N: usize>(root: &TempDir, names: [&str; N]) -> [PathBuf; N] {
    names.map(|name| root.path().join(name))
}

#[trace("FR-193-AC-1")]
#[test]
fn checkouts_that_share_a_build_directory_keep_their_own_stamp() {
    let root = tempfile::tempdir().unwrap();
    let [first, second, target] = paths(&root, ["first", "second", "target"]);
    // Both exist before the first build, so that file times show nothing new in either.
    source(&first);
    source(&second);
    let [first_revision, second_revision] = [commit(&first), commit(&second)];
    assert_ne!(first_revision, second_revision);

    assert_eq!(stamp(&first, &target), format!("{first_revision} clean"));
    assert_eq!(stamp(&second, &target), format!("{second_revision} clean"));
    assert_eq!(stamp(&first, &target), format!("{first_revision} clean"));
}

#[trace("FR-193-AC-2", "FR-193-AC-3")]
#[test]
fn only_the_cargo_marker_leaves_a_build_clean() {
    let root = tempfile::tempdir().unwrap();
    let [checkout, target] = paths(&root, ["checkout", "target"]);
    source(&checkout);
    let revision = commit(&checkout);

    fs::write(checkout.join(".cargo-ok"), "").unwrap();
    assert_eq!(stamp(&checkout, &target), format!("{revision} clean"));
    let tracked = checkout.join("name");
    let committed = fs::read(&tracked).unwrap();
    fs::write(&tracked, "modified").unwrap();
    assert_eq!(stamp(&checkout, &target), format!("{revision} dirty"));
    fs::write(&tracked, committed).unwrap();
    assert_eq!(stamp(&checkout, &target), format!("{revision} clean"));
    fs::write(checkout.join("untracked"), "").unwrap();
    assert_eq!(stamp(&checkout, &target), format!("{revision} dirty"));
}

#[trace("FR-193-AC-4")]
#[test]
fn a_source_tree_without_a_revision_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let [unversioned, target] = paths(&root, ["unversioned", "target"]);
    source(&unversioned);
    assert_eq!(stamp(&unversioned, &target), "unknown unknown");
}
