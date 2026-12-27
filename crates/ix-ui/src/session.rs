// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Invocation-scoped ownership of the diagnostic writer.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};

use ix_cli_kit::streams::{ColorDecision, Diagnostics, DiagnosticsFormat};
use ix_trace_rs::implements;

use crate::{Capabilities, ProgressSession, Prompt, PromptAnswer, Record, Renderer, Severity};

/// The single diagnostic output owner for a command invocation.
///
/// A progress view borrows the writer and can yield it to a prompt before
/// returning it to the session for final reporting.
pub struct TerminalSession<'a, W: Write> {
    writer: &'a mut W,
    renderer: Renderer,
    format: DiagnosticsFormat,
    input_terminal: bool,
    final_errors: Arc<Mutex<HashSet<String>>>,
}

/// The diagnostic writer of one invocation, lent to two presentations.
///
/// The presentations take turns. A frame that is still live must finish or yield before
/// the other presentation writes.
pub struct SharedWriter<'r, 'w, W>(&'r RefCell<&'w mut W>);

impl<W: Write> SharedWriter<'_, '_, W> {
    fn with<T>(&self, work: impl FnOnce(&mut W) -> io::Result<T>) -> io::Result<T> {
        let mut writer = self
            .0
            .try_borrow_mut()
            .map_err(|_| io::Error::other("The diagnostic writer is in use."))?;
        work(&mut writer)
    }
}

impl<W: Write> Write for SharedWriter<'_, '_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.with(|writer| writer.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.with(Write::flush)
    }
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
            final_errors: Arc::default(),
        }
    }

    /// Keep stderr static while the invocation writes a machine result.
    ///
    /// A human diagnostic terminal still takes a confirmation, in plain text.
    #[must_use]
    #[implements("FR-048-AC-7", "FR-048-AC-13", "FR-051-AC-4")]
    pub fn with_machine_result(mut self) -> Self {
        self.renderer.capabilities =
            Capabilities::new(self.renderer.width(), self.interactive(), false, true);
        self
    }

    /// Whether a person reads this session on a terminal without a machine result.
    #[must_use]
    pub const fn interactive(&self) -> bool {
        self.renderer.capabilities.interactive()
    }

    /// Write one typed diagnostic and flush the diagnostic writer.
    ///
    /// # Errors
    ///
    /// Returns the caller's writer error or a serialization error.
    #[implements("FR-048-AC-6", "FR-048-AC-12")]
    pub fn diagnostic(&mut self, record: Record<'_>) -> io::Result<()> {
        write_diagnostic(self.writer, self.renderer, self.format, record)
    }

    /// Deliver a user-requested generated credential on the result path.
    ///
    /// # Errors
    /// Returns a writer error or rejects control characters in the label or value.
    #[implements("FR-104-AC-1")]
    pub fn explicit_secret(&mut self, label: &str, value: &str) -> io::Result<()> {
        if label.chars().chain(value.chars()).any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid secret result.",
            ));
        }
        writeln!(self.writer, "{label}: {value}")?;
        self.writer.flush()
    }

    /// Write a final diagnostic, skipping errors already delivered in this session.
    ///
    /// # Errors
    ///
    /// Returns the caller's writer error or a serialization error.
    #[implements("FR-048-AC-12")]
    pub fn final_diagnostic(&mut self, record: Record<'_>) -> io::Result<()> {
        let key = final_error_key(record);
        if key.as_ref().is_some_and(|key| {
            self.final_errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(key)
        }) {
            return Ok(());
        }
        self.diagnostic(record)?;
        if let Some(key) = key {
            self.final_errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key);
        }
        Ok(())
    }

    /// Lend the diagnostic writer to two presentations of one operation.
    ///
    /// An operation uses the second one for the presentation of a nested operation while it
    /// still owns its own. Errors that either one delivered count as delivered here.
    #[implements("FR-048-AC-12")]
    pub fn share<T>(
        &mut self,
        work: impl FnOnce(
            &mut TerminalSession<'_, SharedWriter<'_, '_, W>>,
            &mut TerminalSession<'_, SharedWriter<'_, '_, W>>,
        ) -> T,
    ) -> T {
        let writer = RefCell::new(&mut *self.writer);
        let (mut outer, mut nested) = (SharedWriter(&writer), SharedWriter(&writer));
        let mut outer = TerminalSession {
            writer: &mut outer,
            renderer: self.renderer,
            format: self.format,
            input_terminal: self.input_terminal,
            final_errors: Arc::clone(&self.final_errors),
        };
        let mut nested = TerminalSession {
            writer: &mut nested,
            renderer: self.renderer,
            format: self.format,
            input_terminal: self.input_terminal,
            final_errors: Arc::clone(&self.final_errors),
        };
        work(&mut outer, &mut nested)
    }

    /// Borrow the diagnostic writer for one progress presentation.
    #[must_use]
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn progress(&mut self) -> ProgressSession<'_, W> {
        ProgressSession::new(self.renderer, self.writer).with_session_policy(
            self.input_terminal,
            self.format,
            &self.final_errors,
        )
    }

    /// Present an interaction when both the diagnostic writer and stdin are terminals.
    ///
    /// Next to a machine result only a confirmation is available.
    ///
    /// # Errors
    ///
    /// Returns an error from terminal input, output, or mode restoration.
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn prompt(&mut self, prompt: Prompt<'_>) -> io::Result<PromptAnswer> {
        self.renderer
            .terminal_prompt(self.writer, self.input_terminal, prompt)
    }

    /// Present an interactive prompt that also observes invocation cancellation.
    ///
    /// # Errors
    /// Returns an error from terminal input, output, or mode restoration.
    #[implements("FR-048-AC-11", "FR-051-AC-4", "FR-069-AC-5")]
    pub fn prompt_cancellable(
        &mut self,
        prompt: Prompt<'_>,
        mut cancelled: impl FnMut() -> bool,
    ) -> io::Result<PromptAnswer> {
        self.renderer.terminal_prompt_with_cancellation(
            self.writer,
            self.input_terminal,
            prompt,
            Some(&mut cancelled),
        )
    }
}

pub(crate) fn final_error_key(record: Record<'_>) -> Option<String> {
    // The kit encoding includes the typed fields even on a human output surface.
    if record.severity == Severity::Error {
        return record.render_json().ok();
    }
    None
}

pub(crate) fn write_diagnostic(
    writer: &mut impl Write,
    renderer: Renderer,
    format: DiagnosticsFormat,
    record: Record<'_>,
) -> io::Result<()> {
    match format {
        DiagnosticsFormat::Human => writer.write_all(renderer.diagnostic(record).as_bytes())?,
        DiagnosticsFormat::Json => {
            record.write(Diagnostics::new(format, ColorDecision::default()), writer)?;
        }
    }
    writer.flush()
}
