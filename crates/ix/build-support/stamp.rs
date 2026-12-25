// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Record the revision and state of the checkout that is being built (FR-193).
//!
//! It uses only the standard library, so that a test can build it in a small package.

use std::path::Path;
use std::process::Command;

/// A path that never exists. Cargo then runs the build script on every build, and cannot
/// reuse the stamp of another checkout that shares the build directory.
const ALWAYS_STALE: &str = "build-support/always-rerun";
/// The file that Cargo adds to the checkouts that `cargo install --git` builds.
const CARGO_MARKER: &str = ":(exclude).cargo-ok";
const UNKNOWN: &str = "unknown";

fn git(repository: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    String::from_utf8(output.stdout).ok()
}

/// Emit `IX_SOURCE_REVISION`, `IX_SOURCE_SHORT` and `IX_SOURCE_STATE` for `repository`.
pub(crate) fn emit(repository: &Path) {
    let revision = git(repository, &["rev-parse", "HEAD"])
        .map(|head| head.trim().to_owned())
        .filter(|head| head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let status = revision.as_ref().and_then(|_| {
        let status = ["status", "--porcelain", "--untracked-files=normal", "--"];
        git(repository, &[&status[..], &[".", CARGO_MARKER]].concat())
    });
    let state = match status {
        Some(status) if status.is_empty() => "clean",
        Some(_) => "dirty",
        None => UNKNOWN,
    };
    let revision = revision.as_deref().unwrap_or(UNKNOWN);
    let short = revision.get(..8).unwrap_or(revision);
    println!("cargo:rerun-if-changed={ALWAYS_STALE}");
    println!("cargo:rustc-env=IX_SOURCE_REVISION={revision}");
    println!("cargo:rustc-env=IX_SOURCE_SHORT={short}");
    println!("cargo:rustc-env=IX_SOURCE_STATE={state}");
}
