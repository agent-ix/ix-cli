// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared styles and per-stream capability resolution.

use std::env;
use std::io::{IsTerminal, Stderr, Stdout};

use ix_cli_kit::streams::ColorChoice;
use ix_trace_rs::implements;

use crate::PromptKind;

#[cfg(not(unix))]
use console_columns as terminal_columns;
#[cfg(unix)]
use unix_columns as terminal_columns;

/// The user's resolved IX theme setting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Theme {
    /// Select a palette from the terminal background when known.
    #[default]
    Auto,
    /// Use the light-background palette.
    Light,
    /// Use the dark-background palette.
    Dark,
}

/// Background preference supplied by the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Background {
    /// Light terminal background.
    Light,
    /// Dark terminal background.
    Dark,
}

/// What one destination can present.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Surface {
    /// A pipe, a file or a dumb terminal.
    Static,
    /// A terminal next to a machine result, which gets plain text only.
    Plain,
    /// A terminal with redraws and styles.
    Interactive,
}

/// Facts for a single destination, such as stdout or stderr.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities {
    columns: usize,
    surface: Surface,
    colored: bool,
    pub(crate) cursor_visible: bool,
}

impl Capabilities {
    /// Resolve facts for human or machine output.
    ///
    /// For a dumb terminal pass `terminal = false`. The width is measured in
    /// display cells and has a minimum of two cells.
    #[must_use]
    #[implements("FR-048-AC-2")]
    #[implements("FR-048-AC-7")]
    pub fn new(columns: usize, terminal: bool, no_color: bool, machine: bool) -> Self {
        let surface = match (terminal, machine) {
            (true, false) => Surface::Interactive,
            (true, true) => Surface::Plain,
            (false, _) => Surface::Static,
        };
        let interactive = matches!(surface, Surface::Interactive);
        Self {
            columns: columns.max(2),
            surface,
            colored: ColorChoice::Auto.decide(interactive, no_color),
            cursor_visible: true,
        }
    }

    /// Resolve stdout separately from stdin and stderr.
    #[must_use]
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn stdout(stream: &Stdout, terminal_controls: bool, no_color: bool) -> Self {
        let terminal = terminal_controls && stream.is_terminal();
        let columns = if terminal {
            terminal_columns(stream)
        } else {
            80
        };
        Self::new(columns, terminal, no_color, false)
    }

    /// Resolve stderr separately from stdin and stdout.
    #[must_use]
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn stderr(stream: &Stderr, terminal_controls: bool, no_color: bool) -> Self {
        let terminal = terminal_controls && stream.is_terminal();
        let columns = if terminal {
            terminal_columns(stream)
        } else {
            80
        };
        Self::new(columns, terminal, no_color, false)
    }

    /// Record the current cursor state when reusing a terminal already
    /// controlled by another UI session.
    #[must_use]
    pub const fn with_cursor_visible(mut self, visible: bool) -> Self {
        self.cursor_visible = visible;
        self
    }

    /// Whether this surface supports interactive presentation.
    #[must_use]
    pub const fn interactive(self) -> bool {
        matches!(self.surface, Surface::Interactive)
    }

    /// Whether this surface can ask the question of a prompt.
    ///
    /// Next to a machine result, a terminal still takes a confirmation in plain text.
    #[implements("FR-048-AC-13")]
    pub(crate) const fn asks(self, kind: PromptKind<'_>) -> bool {
        match self.surface {
            Surface::Static => false,
            Surface::Plain => matches!(kind, PromptKind::Confirm(_)),
            Surface::Interactive => true,
        }
    }

    /// Available columns, in display cells.
    #[must_use]
    pub const fn columns(self) -> usize {
        self.columns
    }
}

#[cfg(unix)]
fn unix_columns(stream: impl std::os::fd::AsFd) -> usize {
    rustix::termios::tcgetwinsize(stream)
        .ok()
        .map(|size| usize::from(size.ws_col))
        .filter(|columns| *columns != 0)
        .unwrap_or(80)
}

#[cfg(not(unix))]
fn console_columns<T>(_stream: T) -> usize {
    crossterm::terminal::size()
        .map(|(columns, _)| usize::from(columns))
        .unwrap_or(80)
}

/// The presentation policy for one caller-owned stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Renderer {
    pub(crate) capabilities: Capabilities,
    light: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Style {
    Accent,
    BoldAccent,
    Warning,
    Error,
    Neutral,
    Dim,
    Url,
    Orbit(u8),
}

impl Renderer {
    /// Apply the resolved theme without changing the stream's capabilities.
    #[must_use]
    #[implements("FR-048-AC-2")]
    pub const fn with_theme(self, theme: Theme, background: Option<Background>) -> Self {
        Self::new(self.capabilities, theme, background)
    }

    /// Resolve this process's theme and terminal settings for stdout.
    #[must_use]
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn process_stdout(stream: &Stdout) -> Self {
        Self::process(|controls, no_color| Capabilities::stdout(stream, controls, no_color))
    }

    /// Resolve this process's theme and terminal settings for stderr.
    #[must_use]
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn process_stderr(stream: &Stderr) -> Self {
        Self::process(|controls, no_color| Capabilities::stderr(stream, controls, no_color))
    }

    fn process(capabilities: impl FnOnce(bool, bool) -> Capabilities) -> Self {
        let theme = match env::var("IX_THEME").as_deref() {
            Ok("light") => Theme::Light,
            Ok("dark") => Theme::Dark,
            _ => Theme::Auto,
        };
        let controls = env::var_os("TERM").is_none_or(|term| term != "dumb");
        let no_color = env::var_os("NO_COLOR").is_some();
        Self::new(capabilities(controls, no_color), theme, None)
    }

    /// Resolve the IX palette against the supplied background.
    #[must_use]
    #[implements("FR-048-AC-2")]
    pub const fn new(
        capabilities: Capabilities,
        theme: Theme,
        background: Option<Background>,
    ) -> Self {
        let light = match theme {
            Theme::Auto => matches!(background, Some(Background::Light)),
            Theme::Light => true,
            Theme::Dark => false,
        };
        Self {
            capabilities,
            light,
        }
    }

    pub(crate) const fn width(self) -> usize {
        self.capabilities.columns
    }

    pub(crate) fn paint(self, style: Style, text: &str) -> String {
        if !self.capabilities.colored || text.is_empty() {
            return text.to_owned();
        }
        match (style, self.light) {
            (Style::Accent, false) => format!("\x1b[36m{text}\x1b[0m"),
            (Style::Accent, true) => format!("\x1b[38;5;30m{text}\x1b[0m"),
            (Style::BoldAccent, false) => format!("\x1b[1;36m{text}\x1b[0m"),
            (Style::BoldAccent, true) => format!("\x1b[1;38;5;30m{text}\x1b[0m"),
            (Style::Warning, false) => format!("\x1b[33m{text}\x1b[0m"),
            (Style::Warning, true) => format!("\x1b[38;5;94m{text}\x1b[0m"),
            (Style::Error, _) => format!("\x1b[38;5;167m{text}\x1b[0m"),
            (Style::Neutral, false) => format!("\x1b[90m{text}\x1b[0m"),
            (Style::Neutral, true) => format!("\x1b[38;5;240m{text}\x1b[0m"),
            (Style::Dim, _) => format!("\x1b[2m{text}\x1b[0m"),
            (Style::Url, false) => format!("\x1b[4;36m{text}\x1b[0m"),
            (Style::Url, true) => format!("\x1b[4;38;5;30m{text}\x1b[0m"),
            (Style::Orbit(tone), _) => format!("\x1b[38;5;{tone}m{text}\x1b[0m"),
        }
    }
}
