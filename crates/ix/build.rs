// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Record the source revision in the Rust host.

#![forbid(unsafe_code)]

use std::path::PathBuf;

#[path = "build-support/stamp.rs"]
mod stamp;

fn main() {
    // Read at run time: Cargo can run a script that it compiled for another checkout.
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    stamp::emit(&manifest.join("../.."));
}
