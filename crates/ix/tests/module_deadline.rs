// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The deadline and the child group must make progress before the sink can.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

#[allow(dead_code, reason = "shared disposable module author workspace")]
mod authoring;

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use ix_cli_kit::Outcome;
use ix_trace_rs::trace;
use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::unistd::Pid;

#[test]
#[trace("FR-137-AC-3")]
fn a_blocked_diagnostic_cannot_keep_a_timed_case_alive() {
    let work = authoring::Workspace::new();
    let pid = work.path("owned");
    let later = work.path("later");
    let suite = format!(
        r#"[[cases]]
name = "blocked"
command = ["demo", "ask"]
arguments = ["blocked-diagnostic={}"]
timeout_seconds = 1
expect = {{ report = "ok" }}

[[cases]]
name = "after"
command = ["demo", "raw"]
arguments = ["record", "{}"]
expect = {{ exit = 0 }}
"#,
        pid.display(),
        later.display()
    );
    let module = work.executable("synthetic", &suite);
    // A full stream from before launch makes even the first diagnostic block.
    let (mut reader, mut writer) = UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    let mut filled = 0;
    loop {
        match writer.write(&[b'x'; 4096]) {
            Ok(0) => panic!("the sink closed during setup"),
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("{error}"),
        }
    }
    writer.set_nonblocking(false).unwrap();
    let mut host = work
        .command()
        .args(["module", "test"])
        .arg(module)
        .stdout(Stdio::piped())
        .stderr(Stdio::from(OwnedFd::from(writer)))
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mut reaped = false;
    while start.elapsed() < Duration::from_secs(6) {
        if let Ok(raw) = fs::read_to_string(&pid) {
            let target = Pid::from_raw(raw.trim().parse().unwrap());
            if kill(target, None) == Err(Errno::ESRCH) {
                reaped = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(15));
    }
    // Drain even on regression, so both processes can exit and the test fails cleanly.
    reader
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut bytes = Vec::new();
    let drained = reader.read_to_end(&mut bytes);
    if drained.is_err() {
        let _ = host.kill();
    }
    let result = host.wait_with_output().unwrap();
    drained.unwrap();
    let diagnostics = String::from_utf8(bytes.split_off(filled)).unwrap();
    assert!(pid.is_file(), "{diagnostics}");
    assert!(
        reaped,
        "supervisor left its child alive until the diagnostic reader resumed"
    );
    assert_eq!(
        result.status.code(),
        Some(i32::from(Outcome::Refused.code()))
    );
    assert!(result.stdout.is_empty());
    assert!(!later.exists());
    let record: serde_json::Value =
        serde_json::from_str(diagnostics.lines().last().unwrap()).unwrap();
    let field = |name| record.get(name).and_then(serde_json::Value::as_str);
    assert_eq!(field("kind"), Some("fixture_failed"));
    assert_eq!(field("subject"), Some("blocked"));
    assert!(field("message").unwrap().contains("1 seconds"));
}
