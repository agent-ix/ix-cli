// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cursor and input mode lifetimes for interactive sessions.

use std::io::{self, Write};

use crossterm::terminal::{disable_raw_mode, enable_raw_mode, is_raw_mode_enabled};
use ix_trace_rs::implements;

use crate::Capabilities;

/// In-place view on a caller-owned terminal writer.
///
/// Dropping this view restores a visible cursor and leaves its latest frame.
pub struct LiveFrame<'a, W: Write> {
    writer: &'a mut W,
    lines: usize,
    interactive: bool,
    cursor_hidden: bool,
}

impl<'a, W: Write> LiveFrame<'a, W> {
    /// Create a view. Pass the capabilities resolved for this writer.
    #[must_use]
    pub const fn new(writer: &'a mut W, capabilities: Capabilities) -> Self {
        Self {
            writer,
            lines: 0,
            interactive: capabilities.interactive(),
            cursor_hidden: false,
        }
    }

    /// Replace the previous frame with trusted output from the renderer.
    ///
    /// # Errors
    ///
    /// Returns the writer's I/O error.
    #[implements("FR-048-AC-4")]
    pub fn draw(&mut self, frame: &str) -> io::Result<()> {
        if !self.interactive {
            return Ok(());
        }
        if !self.cursor_hidden {
            self.cursor_hidden = true;
            self.writer.write_all(b"\x1b[?25l")?;
        }
        if self.lines > 0 {
            write!(self.writer, "\r\x1b[{}A\x1b[J", self.lines)?;
        }
        self.lines = 0;
        for line in frame.lines() {
            write!(self.writer, "{line}\r\n")?;
            self.lines += 1;
        }
        self.writer.flush()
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
        if self.cursor_hidden {
            self.writer.write_all(b"\x1b[?25h")?;
            self.writer.flush()?;
            self.cursor_hidden = false;
        }
        Ok(())
    }
}

impl<W: Write> Drop for LiveFrame<'_, W> {
    fn drop(&mut self) {
        let _ = self.restore_cursor();
    }
}

pub(crate) struct RawMode(bool);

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
