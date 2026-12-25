// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Commands of the optional `agent-ix/auth` module (FR-171, FR-172).

#![forbid(unsafe_code)]

mod browser;
mod command;
mod device;
mod error;
mod host;
mod login;
mod session;
mod transport;

#[cfg(test)]
mod tests;

pub use command::{login, logout, whoami};
