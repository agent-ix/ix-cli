// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! One program on a pseudoterminal that asks more than one question.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nix::pty::{Winsize, openpty};

use super::{Test, run};

const QUIET: Duration = Duration::from_secs(60);

pub(super) struct Terminal {
    child: Child,
    keys: File,
    shown: Receiver<Vec<u8>>,
    reader: Option<JoinHandle<()>>,
    transcript: String,
}

impl Terminal {
    pub(super) fn start(mut command: Command) -> Test<Self> {
        let pair = openpty(
            Some(&Winsize {
                ws_row: 50,
                ws_col: 1_000,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )?;
        let terminal = File::from(pair.slave);
        let keys = File::from(pair.master);
        let child = command
            .env("TERM", "xterm-256color")
            .stdin(terminal.try_clone()?)
            .stdout(terminal.try_clone()?)
            .stderr(terminal)
            .spawn()?;
        // The command keeps copies of the terminal, which would hide its end.
        drop(command);
        let mut screen = keys.try_clone()?;
        let (sender, shown) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = screen.read(&mut buffer) {
                if sender
                    .send(buffer.get(..count).unwrap_or_default().to_vec())
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            keys,
            shown,
            reader: Some(reader),
            transcript: String::new(),
        })
    }

    /// Wait until the screen shows `question`, then type `keys`.
    pub(super) fn answer(&mut self, question: &str, keys: &str) -> Test {
        while !self.transcript.contains(question) {
            let bytes = self
                .shown
                .recv_timeout(QUIET)
                .map_err(|error| format!("{error}, without {question:?}: {}", self.transcript))?;
            self.transcript.push_str(&String::from_utf8_lossy(&bytes));
        }
        self.keys.write_all(keys.as_bytes())?;
        Ok(())
    }

    pub(super) fn ended(&mut self) -> Test<bool> {
        Ok(self.child.try_wait()?.is_some())
    }

    pub(super) fn interrupt(&self) -> Test {
        run(Command::new("/bin/kill").args(["-INT", &self.child.id().to_string()]))?;
        Ok(())
    }

    /// Wait for the end of the program and return everything that it showed.
    pub(super) fn finish(mut self) -> Test<(ExitStatus, String)> {
        let status = self.child.wait()?;
        if let Some(reader) = self.reader.take() {
            reader.join().map_err(|_| "the screen reader panicked")?;
        }
        for bytes in self.shown.try_iter() {
            self.transcript.push_str(&String::from_utf8_lossy(&bytes));
        }
        Ok((status, std::mem::take(&mut self.transcript)))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Only a failed test leaves its program running.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
