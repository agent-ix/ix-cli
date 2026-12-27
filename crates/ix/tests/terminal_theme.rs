// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exercise palette selection through the assembled host on a pseudo-terminal.

#![cfg(unix)]

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};

use ix_trace_rs::trace;
use nix::pty::openpty;

#[test]
#[trace("FR-048-AC-2")]
fn the_selected_config_theme_styles_stdout_and_the_environment_overrides_it() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let settings = temporary.path().join("config.yaml");
    fs::write(&settings, "theme: light\n")?;
    fs::set_permissions(settings, fs::Permissions::from_mode(0o600))?;

    for (theme, expected) in [(None, "\x1b[38;5;240m["), (Some("dark"), "\x1b[90m[")] {
        let pty = openpty(None, None)?;
        let slave = File::from(pty.slave);
        let mut master = File::from(pty.master);
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        command
            .env_clear()
            .env("TERM", "xterm-256color")
            .env("HOME", temporary.path())
            .current_dir(temporary.path())
            .arg("--config-root")
            .arg(temporary.path())
            .args(["--no-project-config", "config", "get", "theme"])
            .stdin(Stdio::null())
            .stdout(Stdio::from(slave))
            .stderr(Stdio::piped());
        if let Some(theme) = theme {
            command.env("IX_THEME", theme);
        }
        let child = command.spawn()?;
        drop(command);
        let mut bytes = Vec::new();
        match master.read_to_end(&mut bytes) {
            Ok(_) => (),
            Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => (),
            Err(error) => return Err(error),
        }
        let output = child.wait_with_output()?;
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains(if theme.is_none() {
                "— light"
            } else {
                "— dark"
            }),
            "{text:?}"
        );
        assert!(text.contains(expected), "{text:?}");
    }
    Ok(())
}
