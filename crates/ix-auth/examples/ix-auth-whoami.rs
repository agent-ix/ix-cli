// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Entrypoint of `ix whoami`.

use std::process::ExitCode;

fn main() -> ExitCode {
    ix_auth::whoami()
}
