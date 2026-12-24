// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared styles and per-stream capability resolution.

use ix_cli_kit::streams::ColorChoice;
use ix_trace_rs::implements;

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

/// Facts for a single destination, such as stdout or stderr.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities {
    columns: usize,
    interactive: bool,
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
        let interactive = terminal && !machine;
        Self {
            columns: columns.max(2),
            interactive,
            colored: ColorChoice::Auto.decide(interactive, no_color),
            cursor_visible: true,
        }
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
        self.interactive
    }

    /// Available columns, in display cells.
    #[must_use]
    pub const fn columns(self) -> usize {
        self.columns
    }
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
