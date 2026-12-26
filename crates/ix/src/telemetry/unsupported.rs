// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Fail-closed filesystem adapter for targets without effective-access checks.

use std::path::{Path, PathBuf};

use ix_telemetry::{ExportError, Exporter};
use ix_trace_rs::implements;

use super::Window;

#[implements("FR-087-AC-4")]
pub(crate) fn file_opt_in(_: &Path) -> bool {
    false
}

#[implements("FR-089-AC-2", "FR-089-AC-4")]
pub(super) fn exporter(_: Option<PathBuf>, _: Window) -> Result<Box<dyn Exporter>, ExportError> {
    Err(ExportError::Unavailable)
}
