// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Best-effort start of the desktop's browser.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use ix_programs::find_program;
use ix_trace_rs::implements;
use url::Url;

/// Starts the browser for `page` when a desktop session has an opener.
///
/// The caller has already shown the address, so a failure needs no report.
#[implements("FR-171-AC-6")]
pub(crate) fn open(page: &Url, environment: &impl Fn(&str) -> Option<OsString>) {
    if ["IX_NO_BROWSER", "NO_BROWSER"]
        .iter()
        .any(|name| is_set(environment(name)))
    {
        return;
    }
    let Some((program, arguments)) = opener(environment) else {
        return;
    };
    let mut command = Command::new(program);
    command
        .args(arguments)
        .arg(page.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Interrupting the login must not close the browser.
        command.process_group(0);
    }
    let _ = command.spawn();
}

fn is_set(value: Option<OsString>) -> bool {
    value.is_some_and(|value| {
        let value = value.to_string_lossy().trim().to_lowercase();
        ["1", "true", "yes", "on"].contains(&value.as_str())
    })
}

fn opener(
    environment: &impl Fn(&str) -> Option<OsString>,
) -> Option<(PathBuf, &'static [&'static str])> {
    if cfg!(target_os = "macos") {
        return Some((PathBuf::from("/usr/bin/open"), &[]));
    }
    let desktop = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| environment(name).is_some_and(|value| !value.is_empty()));
    let path = environment("PATH").filter(|_| desktop)?;
    let find = |name| find_program(name, &path);
    find("xdg-open")
        .map(|program| (program, &[][..]))
        .or_else(|| find("gio").map(|program| (program, &["open"][..])))
}
