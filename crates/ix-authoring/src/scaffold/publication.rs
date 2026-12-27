// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The second creator arrives after the initial lookup and staging.

use super::{AuthoringError, fs, publish};
use ix_trace_rs::trace;

#[test]
#[trace("FR-135-AC-2")]
fn an_empty_directory_created_during_validation_wins() -> std::io::Result<()> {
    let root = tempfile::tempdir()?;
    let destination = root.path().join("tool");
    let stage = tempfile::tempdir_in(root.path())?;
    let candidate = stage.path().join("tool");
    fs::create_dir(&candidate)?;
    fs::write(candidate.join("ix-module.toml"), "staged")?;
    fs::create_dir(&destination)?;
    assert!(matches!(
        publish(&candidate, destination.clone()),
        Err(AuthoringError::DestinationExists(_))
    ));
    assert!(destination.read_dir()?.next().is_none());
    assert!(candidate.join("ix-module.toml").is_file());
    Ok(())
}
