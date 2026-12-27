// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_telemetry::{Consent, Measurement, Operation};
use ix_trace_rs::trace;

use super::*;

const DRIVER: &str = "IX_TEST_TELEMETRY_UMASK_ROOT";
const TEST: &str =
    "telemetry::local::creation_tests::restrictive_umask_keeps_new_telemetry_files_usable";

#[test]
#[trace("FR-089-AC-3")]
fn restrictive_umask_keeps_new_telemetry_files_usable() -> std::io::Result<()> {
    if let Some(path) = std::env::var_os(DRIVER) {
        let directory = root(Path::new(&path), false)?;
        open_directory(&directory, "telemetry".as_ref(), false)?;
        let sink = LocalExporter::new(
            path.into(),
            Window::until(Instant::now() + Duration::from_secs(5)),
        );
        rustix::process::umask(Mode::from_bits_truncate(0o277));
        let event = Measurement::start(Operation::Config, Consent::Enabled)
            .and_then(|measurement| measurement.finish(Outcome::Ok).admit(Consent::Enabled))
            .ok_or_else(|| std::io::Error::other("missing fixture event"))?;
        assert_eq!(sink.export(&event), Ok(()));
        return Ok(());
    }

    let temporary = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let root = temporary.path().canonicalize()?;
    std::fs::create_dir(root.join("telemetry"))?;
    std::fs::set_permissions(
        root.join("telemetry"),
        std::fs::Permissions::from_mode(0o700),
    )?;
    let child = Command::new(std::env::current_exe()?)
        .args(["--exact", TEST, "--test-threads=1"])
        .env(DRIVER, &root)
        .output()?;
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    for file in [LOCK, PUBLISHED] {
        let metadata = std::fs::metadata(root.join("telemetry").join(file))?;
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o600);
    }
    Ok(())
}
