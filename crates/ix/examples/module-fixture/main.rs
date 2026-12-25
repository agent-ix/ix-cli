// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic module executable. Its host tests run on Unix.

#[cfg(unix)]
mod fixture;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    fixture::run()
}

#[cfg(not(unix))]
fn main() {}
