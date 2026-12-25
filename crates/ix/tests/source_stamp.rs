// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The build script's source stamp, built in a small package (FR-193).
//!
//! The package holds the host's own `build.rs`, in two checkouts that share one build
//! directory. The test needs `git`.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ix_trace_rs::trace;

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

/// A committed workspace whose one package prints its stamp.
fn checkout(root: &Path) -> String {
    let package = root.join("crates/ix");
    fs::create_dir_all(package.join("src")).unwrap();
    fs::create_dir_all(package.join("build-support")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/ix\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), "Cargo.lock\n").unwrap();
    fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"stamped\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        package.join("src/main.rs"),
        "fn main() {\n    println!(\"{} {}\", env!(\"IX_SOURCE_REVISION\"), \
         env!(\"IX_SOURCE_STATE\"));\n}\n",
    )
    .unwrap();
    let host = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in ["build.rs", "build-support/stamp.rs"] {
        fs::copy(host.join(file), package.join(file)).unwrap();
    }
    // Makes the two commits differ.
    fs::write(root.join("name"), root.display().to_string()).unwrap();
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

#[trace("FR-193-AC-1", "FR-193-AC-2", "FR-193-AC-3")]
#[test]
fn each_build_is_stamped_with_its_own_checkout() {
    let root = tempfile::tempdir().unwrap();
    let [first, second, target] = ["first", "second", "target"].map(|name| root.path().join(name));
    // Both exist before the first build, so that file times show nothing new in either.
    let first_revision = checkout(&first);
    let second_revision = checkout(&second);
    assert_ne!(first_revision, second_revision);

    assert_eq!(stamp(&first, &target), format!("{first_revision} clean"));
    assert_eq!(stamp(&second, &target), format!("{second_revision} clean"));
    assert_eq!(stamp(&first, &target), format!("{first_revision} clean"));

    fs::write(first.join(".cargo-ok"), "").unwrap();
    assert_eq!(stamp(&first, &target), format!("{first_revision} clean"));
    fs::write(first.join("untracked"), "").unwrap();
    assert_eq!(stamp(&first, &target), format!("{first_revision} dirty"));
}
