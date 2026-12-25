// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cursor and input mode lifetimes for interactive sessions.

use std::io::{self, Write};
#[cfg(unix)]
use std::os::fd::{AsFd, OwnedFd};

#[cfg(not(unix))]
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, is_raw_mode_enabled};
use ix_trace_rs::implements;
#[cfg(unix)]
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};

use crate::Capabilities;

/// In-place view on a caller-owned terminal writer.
///
/// Dropping this view restores the caller's cursor state and leaves its latest frame.
pub struct LiveFrame<'a, W: Write> {
    writer: &'a mut W,
    lines: usize,
    interactive: bool,
    cursor: CursorState,
    failed: bool,
}

enum CursorState {
    InitiallyHidden,
    Visible,
    HiddenByFrame,
}

impl<'a, W: Write> LiveFrame<'a, W> {
    /// Create a view. Pass the capabilities resolved for this writer.
    #[must_use]
    pub const fn new(writer: &'a mut W, capabilities: Capabilities) -> Self {
        Self {
            writer,
            lines: 0,
            interactive: capabilities.interactive(),
            cursor: if capabilities.cursor_visible {
                CursorState::Visible
            } else {
                CursorState::InitiallyHidden
            },
            failed: false,
        }
    }

    /// Replace the previous frame with trusted output from the renderer.
    ///
    /// # Errors
    ///
    /// Returns the writer's I/O error.
    #[implements("FR-048-AC-4")]
    #[implements("FR-048-AC-11")]
    pub fn draw(&mut self, frame: &str) -> io::Result<()> {
        if !self.interactive {
            return Ok(());
        }
        if self.failed {
            return Err(io::Error::other("The terminal session has already failed."));
        }
        let result = self.draw_frame(frame);
        if result.is_err() {
            self.failed = true;
            let _ = self.restore_cursor();
        }
        result
    }

    fn draw_frame(&mut self, frame: &str) -> io::Result<()> {
        if matches!(self.cursor, CursorState::Visible) {
            self.cursor = CursorState::HiddenByFrame;
            self.writer.write_all(b"\x1b[?25l")?;
        }
        self.clear_region()?;
        for line in frame.lines() {
            write!(self.writer, "{line}\r\n")?;
            self.lines += 1;
        }
        self.writer.flush()
    }

    pub(crate) fn pause<T>(&mut self, run: impl FnOnce(&mut W) -> io::Result<T>) -> io::Result<T> {
        if self.failed {
            return Err(io::Error::other("The terminal session has already failed."));
        }
        let result = self
            .clear_region()
            .and_then(|()| self.restore_cursor())
            .and_then(|()| run(self.writer));
        if result.is_err() {
            self.failed = true;
            let _ = self.restore_cursor();
        }
        result
    }

    fn clear_region(&mut self) -> io::Result<()> {
        if self.lines > 0 {
            write!(self.writer, "\r\x1b[{}A\x1b[J", self.lines)?;
            self.lines = 0;
        }
        Ok(())
    }

    /// Restore the visible cursor and flush the final frame.
    ///
    /// # Errors
    ///
    /// Returns the writer's I/O error.
    pub fn finish(mut self) -> io::Result<()> {
        self.restore_cursor()
    }

    fn restore_cursor(&mut self) -> io::Result<()> {
        if matches!(self.cursor, CursorState::HiddenByFrame) {
            self.writer.write_all(b"\x1b[?25h")?;
            self.writer.flush()?;
            self.cursor = CursorState::Visible;
        }
        Ok(())
    }
}

impl<W: Write> Drop for LiveFrame<'_, W> {
    fn drop(&mut self) {
        let _ = self.restore_cursor();
    }
}

#[cfg(unix)]
pub(crate) struct RawMode {
    input: OwnedFd,
    previous: Option<Termios>,
}

#[cfg(unix)]
impl RawMode {
    pub(crate) fn enter() -> io::Result<Self> {
        let input = io::stdin().as_fd().try_clone_to_owned()?;
        let previous = tcgetattr(&input)?;
        let mut raw = previous.clone();
        raw.make_raw();
        tcsetattr(&input, OptionalActions::Now, &raw)?;
        Ok(Self {
            input,
            previous: Some(previous),
        })
    }

    pub(crate) fn restore(&mut self) -> io::Result<()> {
        if let Some(previous) = &self.previous {
            tcsetattr(&self.input, OptionalActions::Now, previous)?;
            self.previous = None;
        }
        Ok(())
    }
}

#[cfg(not(unix))]
pub(crate) struct RawMode(bool);

#[cfg(not(unix))]
impl RawMode {
    pub(crate) fn enter() -> io::Result<Self> {
        let enabled = is_raw_mode_enabled()?;
        if !enabled {
            enable_raw_mode()?;
        }
        Ok(Self(!enabled))
    }

    pub(crate) fn restore(&mut self) -> io::Result<()> {
        if self.0 {
            disable_raw_mode()?;
            self.0 = false;
        }
        Ok(())
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}
