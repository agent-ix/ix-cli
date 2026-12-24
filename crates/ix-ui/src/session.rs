// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Invocation-scoped ownership of the diagnostic writer.

use std::io::{self, Write};

use ix_cli_kit::streams::{ColorDecision, Diagnostics, DiagnosticsFormat};
use ix_trace_rs::implements;

use crate::{Capabilities, ProgressSession, Prompt, PromptAnswer, Record, Renderer};

/// The single diagnostic output owner for a command invocation.
///
/// A progress view borrows the writer and can yield it to a prompt before
/// returning it to the session for final reporting.
pub struct TerminalSession<'a, W: Write> {
    writer: &'a mut W,
    renderer: Renderer,
    format: DiagnosticsFormat,
    input_terminal: bool,
}

impl<'a, W: Write> TerminalSession<'a, W> {
    /// Bind the invocation's diagnostic writer and terminal facts.
    ///
    /// JSON diagnostics always use a static diagnostic surface.
    #[must_use]
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn new(
        writer: &'a mut W,
        mut renderer: Renderer,
        format: DiagnosticsFormat,
        input_terminal: bool,
    ) -> Self {
        if matches!(format, DiagnosticsFormat::Json) {
            renderer.capabilities = Capabilities::new(renderer.width(), false, false, true);
        }
        Self {
            writer,
            renderer,
            format,
            input_terminal,
        }
    }

    /// Write one typed diagnostic and flush the diagnostic writer.
    ///
    /// # Errors
    ///
    /// Returns the caller's writer error or a serialization error.
    #[implements("FR-048-AC-6", "FR-048-AC-12")]
    pub fn diagnostic(&mut self, record: Record<'_>) -> io::Result<()> {
        match self.format {
            DiagnosticsFormat::Human => {
                self.writer
                    .write_all(self.renderer.diagnostic(record).as_bytes())?;
            }
            DiagnosticsFormat::Json => {
                record.write(
                    Diagnostics::new(self.format, ColorDecision::default()),
                    self.writer,
                )?;
            }
        }
        self.writer.flush()
    }

    /// Borrow the diagnostic writer for one progress presentation.
    #[must_use]
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn progress(&mut self) -> ProgressSession<'_, W> {
        ProgressSession::new(self.renderer, self.writer).with_input(self.input_terminal)
    }

    /// Present an interaction when both the diagnostic writer and stdin are terminals.
    ///
    /// # Errors
    ///
    /// Returns an error from terminal input, output, or mode restoration.
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn prompt(&mut self, prompt: Prompt<'_>) -> io::Result<PromptAnswer> {
        self.renderer
            .terminal_prompt(self.writer, self.input_terminal, prompt)
    }
}
