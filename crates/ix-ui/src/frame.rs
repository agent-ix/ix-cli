// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! IX orbit, body connectors, and shared diagnostic completion.

use std::time::Duration;

use ix_trace_rs::implements;

use crate::layout::{cells, hanging, line, safe, wrap};
use crate::theme::Style;
use crate::{Record, Renderer, Severity};

/// Lifecycle of a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameStatus {
    /// Work is in progress.
    Running,
    /// The operation has settled successfully or with an advisory.
    Passed,
    /// The operation failed.
    Failed,
}

/// Optional final line of a framed view.
#[derive(Clone, Copy, Debug)]
pub enum Completion<'a> {
    /// A short completion summary.
    Success(&'a str),
    /// The same diagnostic record that the route boundary can serialize.
    Diagnostic(Record<'a>),
}

fn orbit(renderer: Renderer, elapsed: Duration) -> String {
    let planet = renderer.paint(Style::Neutral, "⊙");
    let dot = |glyph: &str, tone| renderer.paint(Style::Orbit(tone), glyph);
    match (elapsed.as_millis() / 240) % 5 {
        0 => format!("  {}  ", renderer.paint(Style::Neutral, "⊚")),
        1 => format!(" {}{planet}{} ", dot("⋅", 60), dot("∘", 117)),
        2 => format!("{} {planet} {}", dot("⋅", 67), dot("∘", 75)),
        3 => format!("{} {planet} {}", dot("∘", 75), dot("⋅", 67)),
        _ => format!(" {}{planet}{} ", dot("∘", 117), dot("⋅", 60)),
    }
}

impl Renderer {
    pub(crate) fn header(
        self,
        out: &mut String,
        title: &str,
        status: FrameStatus,
        elapsed: Duration,
    ) {
        let title = title
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let title = safe(&title);
        let bracket = |text| self.paint(Style::Neutral, text);
        let indicator = match status {
            FrameStatus::Failed => format!("  {}  ", self.paint(Style::Error, "⊗")),
            FrameStatus::Running if self.capabilities.interactive() => orbit(self, elapsed),
            FrameStatus::Passed | FrameStatus::Running => format!("  {}  ", bracket("⊙")),
        };
        if self.width() < 11 {
            for segment in wrap(&format!("[ {title} ]"), self.width()) {
                line(out, 0, &segment);
            }
            return;
        }
        let prefix = format!("{indicator}{} ", bracket("["));
        let segments = wrap(&title, self.width() - 9);
        let last = segments.len().saturating_sub(1);
        for (index, segment) in segments.iter().enumerate() {
            let title = segment
                .split_inclusive('·')
                .map(|part| {
                    part.strip_suffix('·')
                        .map_or_else(|| part.to_owned(), |part| format!("{part}{}", bracket("·")))
                })
                .collect::<String>();
            let suffix = if index == last {
                format!(" {}", bracket("]"))
            } else {
                String::new()
            };
            if index == 0 {
                line(out, 0, &format!("{prefix}{title}{suffix}"));
            } else {
                line(out, 7, &format!("{title}{suffix}"));
            }
        }
    }

    pub(crate) fn connector(self, out: &mut String, glyph: &str, indent: usize) {
        if indent + cells(glyph) <= self.width() {
            line(out, indent, &self.paint(Style::Dim, glyph));
        }
    }

    pub(crate) fn completion(self, out: &mut String, completion: Option<Completion<'_>>) {
        if let Some(completion) = completion {
            out.push('\n');
            match completion {
                Completion::Success(message) => hanging(
                    out,
                    self.width(),
                    &format!("{} ", self.paint(Style::Accent, "✧")),
                    2,
                    &safe(message),
                    str::to_owned,
                ),
                Completion::Diagnostic(record) => self.append_diagnostic(out, record, true),
            }
        }
    }

    /// Render one human diagnostic and its optional remedy.
    ///
    /// The record remains available to the caller for outcome and machine
    /// handling. A command that embeds it in a frame writes it there once.
    #[must_use]
    #[implements("FR-048-AC-6")]
    pub fn diagnostic(self, record: Record<'_>) -> String {
        let mut out = String::new();
        self.append_diagnostic(&mut out, record, false);
        out
    }

    fn append_diagnostic(self, out: &mut String, record: Record<'_>, framed: bool) {
        let (style, word, glyph) = match record.severity {
            Severity::Error => (Style::Error, "error", "⊗"),
            Severity::Warning => (Style::Warning, "warning", "✧"),
        };
        let prefix = if self.capabilities.interactive() {
            if matches!(record.severity, Severity::Warning) && !framed {
                format!("{} ", self.paint(style, "warning:"))
            } else {
                format!("{} ", self.paint(style, glyph))
            }
        } else {
            format!("{word}: ")
        };
        let indent = if self.capabilities.interactive()
            && (framed || matches!(record.severity, Severity::Error))
        {
            2
        } else {
            word.len() + 2
        };
        hanging(
            out,
            self.width(),
            &prefix,
            indent,
            &safe(record.message),
            |text| self.paint(style, text),
        );
        if let Some(remedy) = record.fields.remedy {
            let remedy = format!("Try: {}", safe(remedy));
            hanging(
                out,
                self.width(),
                &" ".repeat(indent),
                indent,
                &remedy,
                str::to_owned,
            );
        }
    }
}
