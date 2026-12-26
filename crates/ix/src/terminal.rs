// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Resolve process terminal facts once at the composition boundary.

#[cfg(all(test, unix))]
#[path = "terminal_tests.rs"]
mod tests;

use std::io::{self, IsTerminal as _, Write};

use clap::ArgMatches;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_config::{CORE, ConfigStore};
use ix_trace_rs::implements;
use ix_ui::{Capabilities, Renderer, TerminalSession, Theme};

pub(crate) struct Terminal {
    pub(crate) stdout: Renderer,
    stderr: Renderer,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
    /// Whether a person sees diagnostics, also those next to a machine result.
    pub(crate) stderr_is_tty: bool,
}

impl Terminal {
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub(crate) fn process(stdout: &io::Stdout, stderr: &io::Stderr) -> Self {
        Self {
            stdout: Renderer::process_stdout(stdout),
            stderr: Renderer::process_stderr(stderr),
            stdin_is_tty: io::stdin().is_terminal(),
            stdout_is_tty: stdout.is_terminal(),
            stderr_is_tty: stderr.is_terminal(),
        }
    }

    /// Apply the invocation's resolved theme on presentation paths that can use it.
    #[implements("FR-048-AC-2")]
    pub(crate) fn configured_theme(&self, args: &ArgMatches) -> Option<Self> {
        if !self.stdout_is_tty && !self.stderr_is_tty {
            return None;
        }
        let roots = crate::config::invocation_roots(args).ok()?;
        let namespaces = [CORE];
        let store = ConfigStore::new(roots, &namespaces).ok()?;
        let core = store
            .snapshot(CORE.id().as_str(), &crate::config::process_env, &[])
            .ok()?;
        let theme = match core.get("theme")?.as_str()? {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::Auto,
        };
        Some(Self {
            stdout: self.stdout.with_theme(theme, None),
            stderr: self.stderr.with_theme(theme, None),
            stdin_is_tty: self.stdin_is_tty,
            stdout_is_tty: self.stdout_is_tty,
            stderr_is_tty: self.stderr_is_tty,
        })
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
            stdout_is_tty: false,
            stderr_is_tty: false,
        }
    }
}
