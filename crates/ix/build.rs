// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Record the source revision in the Rust host.

#![forbid(unsafe_code)]

use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let _identity = ix_cli_kit::version::build::emit_source_provenance("IX", &root);
}
