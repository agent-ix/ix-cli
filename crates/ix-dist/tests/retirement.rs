// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The native distribution must be testable from a checkout without the retired workspace.

use std::fs;
use std::io;
use std::path::Path;

use ix_trace_rs::trace;

#[test]
#[trace("FR-206-AC-4")]
fn a_source_checkout_has_no_typescript_workspace_and_keeps_native_delivery() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in [
        "apps/ix",
        "packages/local",
        "packages/elements",
        "package.json",
        "pnpm-workspace.yaml",
        "pnpm-lock.yaml",
        "tsconfig.json",
        "scripts/build-tools.js",
        "scripts/help.js",
    ] {
        match fs::symlink_metadata(root.join(name)) {
            Ok(_) => return Err(io::Error::other(format!("retired workspace input: {name}"))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    for name in [
        "crates/ix-dist/npm/ix.js",
        "tests/compatibility/Cargo.lock",
        "tests/compatibility/replay.rs",
        "tests/compatibility/argv.tsv",
        "tests/compatibility/age-fixture/secrets.key",
        "tests/compatibility/age-fixture/core.age",
        "tests/compatibility/age-fixture/scalars.age",
    ] {
        let file = fs::symlink_metadata(root.join(name))?;
        if !file.is_file() || file.len() == 0 {
            return Err(io::Error::other(format!("invalid retained input: {name}")));
        }
    }
    Ok(())
}
