// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Operator approval of a planned change through a pseudoterminal.

#![allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "the terminal driver stops the test on a broken terminal"
)]

use std::fs::File;
use std::io::{Read, Write};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use nix::pty::{Winsize, openpty};

/// Answer the first confirmation of an interactive command.
pub(crate) fn answer(command: Command, key: &str) -> Output {
    interact(command, Some(key))
}

/// Run a command that asks nothing, with its diagnostics on a terminal.
#[allow(dead_code, reason = "most commands under test ask for an approval")]
pub(crate) fn watch(command: Command) -> Output {
    interact(command, None)
}

fn interact(mut command: Command, key: Option<&str>) -> Output {
    let size = Winsize {
        ws_row: 50,
        ws_col: 1_000,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pair = openpty(Some(&size), None).unwrap();
    let terminal = File::from(pair.slave);
    let mut master = File::from(pair.master);
    let child = command
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .stdin(terminal.try_clone().unwrap())
        .stdout(Stdio::piped())
        .stderr(terminal.try_clone().unwrap())
        .spawn()
        .unwrap();
    drop(command);
    let mut screen = master.try_clone().unwrap();
    let (sender, shown) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(count @ 1..) = screen.read(&mut buffer) {
            if sender.send(buffer.get(..count).unwrap().to_vec()).is_err() {
                break;
            }
        }
    });
    let mut transcript = Vec::new();
    if let Some(key) = key {
        while !String::from_utf8_lossy(&transcript).contains('?') {
            match shown.recv_timeout(Duration::from_secs(20)) {
                Ok(bytes) => transcript.extend(bytes),
                Err(error) => panic!("{error}: {}", String::from_utf8_lossy(&transcript)),
            }
        }
        master.write_all(key.as_bytes()).unwrap();
    }
    let mut output = child.wait_with_output().unwrap();
    drop(terminal);
    reader.join().unwrap();
    transcript.extend(shown.into_iter().flatten());
    output.stderr = transcript;
    output
}
