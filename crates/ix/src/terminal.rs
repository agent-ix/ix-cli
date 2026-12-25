// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Resolve process terminal facts once at the composition boundary.

#[cfg(all(test, unix))]
#[path = "terminal_tests.rs"]
mod tests;

use std::env;
use std::io::{self, IsTerminal as _, Write};

use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::implements;
use ix_ui::{Capabilities, Renderer, TerminalSession, Theme};

pub(crate) struct Terminal {
    pub(crate) stdout: Renderer,
    stderr: Renderer,
    stdin_is_tty: bool,
}

impl Terminal {
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub(crate) fn process(stdout: &io::Stdout, stderr: &io::Stderr) -> Self {
        let theme = match env::var("IX_THEME").as_deref() {
            Ok("light") => Theme::Light,
            Ok("dark") => Theme::Dark,
            _ => Theme::Auto,
        };
        let controls = env::var_os("TERM").is_none_or(|term| term != "dumb");
        let no_color = env::var_os("NO_COLOR").is_some();
        Self {
            stdout: Renderer::new(
                Capabilities::stdout(stdout, controls, no_color),
                theme,
                None,
            ),
            stderr: Renderer::new(
                Capabilities::stderr(stderr, controls, no_color),
                theme,
                None,
            ),
            stdin_is_tty: io::stdin().is_terminal(),
        }
    }

    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub(crate) fn diagnostic_session<'writer, W: Write>(
        &self,
        writer: &'writer mut W,
        format: DiagnosticsFormat,
    ) -> TerminalSession<'writer, W> {
        TerminalSession::new(writer, self.stderr, format, self.stdin_is_tty)
    }

    /// Plain streams without a terminal, where nobody answers a question.
    pub(crate) fn piped() -> Self {
        let renderer = Renderer::new(
            Capabilities::new(80, false, false, false),
            Theme::Auto,
            None,
        );
        Self {
            stdout: renderer,
            stderr: renderer,
            stdin_is_tty: false,
        }
    }
}
