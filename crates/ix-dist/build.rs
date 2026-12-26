// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bind the staging policy to the release host built from this tree.

#![forbid(unsafe_code)]

use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    println!("cargo:rerun-if-changed=../ix/Cargo.toml");
    let manifest = include_str!("../ix/Cargo.toml")
        .parse::<toml::Table>()
        .expect("the host has a valid manifest");
    let version = manifest
        .get("package")
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .expect("the host declares its version");
    println!("cargo:rustc-env=IX_DIST_HOST_VERSION={version}");
    let _identity = ix_cli_kit::version::build::emit_source_provenance("IX_DIST", &root);
}
