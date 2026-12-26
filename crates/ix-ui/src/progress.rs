// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Terminal phase snapshots, piped progress, and ingress results.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{self, Write};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::implements;
use url::Url;

use crate::layout::{cells, hanging, line, safe};
use crate::session::{final_error_key, write_diagnostic};
use crate::theme::Style;
use crate::{Completion, FrameStatus, LiveFrame, Prompt, PromptAnswer, Record, Renderer};

/// The current phase state supplied by a controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhaseState {
    /// The phase has not started.
    Pending,
    /// Waiting for an execution slot.
    Queued,
    /// The phase is active.
    Running,
    /// The phase completed successfully.
    Done,
    /// The phase failed.
    Failed,
    /// The phase was cancelled.
    Cancelled,
    /// The operation did not attempt the phase.
    Skipped,
}

impl PhaseState {
    const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }
}

/// One immutable service row.
#[derive(Clone, Copy, Debug)]
pub struct PhaseRow<'a> {
    /// Stable service identifier for transition detection.
    pub service: &'a str,
    /// Display name, which can differ from the service identifier.
    pub name: &'a str,
    /// Name of the phase as defined by the command.
    pub phase: &'a str,
    /// Current state.
    pub state: PhaseState,
    /// Optional safe status, such as a ready pod count.
    pub detail: Option<&'a str>,
    /// Duration measured by the controller.
    pub elapsed: Option<Duration>,
    /// Whether this service is ready.
    pub ready: bool,
}

/// Rendering inputs for an entire progress frame at one instant.
#[derive(Clone, Copy, Debug)]
pub struct PhaseSnapshot<'a> {
    /// Canonical route and optional target.
    pub title: &'a str,
    /// Overall operation state.
    pub status: FrameStatus,
    /// Ordered startup context.
    pub preflight: &'a [&'a str],
    /// Ordered service rows.
    pub rows: &'a [PhaseRow<'a>],
    /// Duration since the operation started.
    pub elapsed: Duration,
    /// Optional completion or failure count.
    pub completion: Option<Completion<'a>>,
}

const BRAILLE: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

impl Renderer {
    /// Render a progress snapshot with an injected clock value.
    ///
    /// Use [`ProgressLog`] for redirected streams.
    #[must_use]
    #[implements("FR-048-AC-4")]
    pub fn phases(self, snapshot: PhaseSnapshot<'_>) -> String {
        let mut out = String::new();
        self.header(&mut out, snapshot.title, snapshot.status, snapshot.elapsed);
        self.preflight(&mut out, snapshot.preflight, true);

        let names: Vec<_> = snapshot.rows.iter().map(|row| safe(row.name)).collect();
        let statuses: Vec<_> = snapshot.rows.iter().map(phase_status).collect();
        let times: Vec<_> = snapshot
            .rows
            .iter()
            .map(|row| row.elapsed.map_or_else(String::new, seconds))
            .collect();
        let name_width = names.iter().map(|name| cells(name)).max().unwrap_or(0);
        let status_width = statuses
            .iter()
            .map(|status| cells(status))
            .max()
            .unwrap_or(0);
        let time_width = times.iter().map(String::len).max().unwrap_or(0).max(6);
        let columns_fit = 6 + name_width + status_width + time_width <= self.width();

        for (((row, name), status), time) in
            snapshot.rows.iter().zip(names).zip(statuses).zip(times)
        {
            let glyph = self.phase_marker(row.state, snapshot.elapsed);
            if columns_fit {
                line(
                    &mut out,
                    2,
                    &format!(
                        "{glyph}{name}{} {}{}{time}",
                        " ".repeat(name_width - cells(&name)),
                        status,
                        " ".repeat(self.width() - 5 - name_width - cells(&status) - time.len()),
                    ),
                );
            } else {
                hanging(
                    &mut out,
                    self.width(),
                    &format!("  {glyph}"),
                    4,
                    &name,
                    str::to_owned,
                );
                let detail = [status.as_str(), time.as_str()]
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("  ");
                if !detail.is_empty() {
                    hanging(&mut out, self.width(), "      ", 6, &detail, str::to_owned);
                }
            }
            if row.state == PhaseState::Failed
                && let Some(detail) = row.detail
            {
                hanging(&mut out, self.width(), "      ", 6, &safe(detail), |text| {
                    self.paint(Style::Dim, text)
                });
            }
        }
        let ready = snapshot.rows.iter().filter(|row| row.ready).count();
        let summary = format!(
            "elapsed {} · {ready}/{} ready",
            seconds(snapshot.elapsed),
            snapshot.rows.len()
        );
        hanging(
            &mut out,
            self.width(),
            &format!("  {} ", self.paint(Style::Dim, "•")),
            4,
            &summary,
            |text| self.paint(Style::Dim, text),
        );
        self.completion(&mut out, snapshot.completion);
        out
    }

    fn phase_marker(self, state: PhaseState, elapsed: Duration) -> String {
        let index = usize::try_from(elapsed.as_millis() / 80 % 10).unwrap_or(0);
        let frame = BRAILLE.get(index).copied().unwrap_or('⠋');
        let (glyph, style) = match state {
            PhaseState::Pending => ('·', Style::Dim),
            PhaseState::Queued => ('⏳', Style::Warning),
            PhaseState::Running => (frame, Style::Accent),
            PhaseState::Done => ('•', Style::Accent),
            PhaseState::Failed => ('○', Style::Error),
            PhaseState::Cancelled | PhaseState::Skipped => ('○', Style::Dim),
        };
        let glyph = glyph.to_string();
        format!(
            "{}{}",
            self.paint(style, &glyph),
            " ".repeat(2usize.saturating_sub(cells(&glyph)))
        )
    }

    /// Render rendered-release URLs, grouped by their longest configured
    /// hostname suffix. The result is suitable for human stdout.
    #[must_use]
    #[implements("FR-048-AC-4")]
    pub fn ingress(self, urls: &[&str], suffixes: &[&str]) -> String {
        let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
        for url in urls {
            let key = ingress_host(url, suffixes);
            if let Some((_, members)) = groups.iter_mut().find(|(host, _)| *host == key) {
                members.push(url);
            } else {
                groups.push((key, vec![url]));
            }
        }
        let mut out = String::new();
        for (index, (host, members)) in groups.into_iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            hanging(
                &mut out,
                self.width(),
                &format!("  {} ", self.paint(Style::Accent, "◎")),
                4,
                &format!("Ingress · {}", safe(&host)),
                str::to_owned,
            );
            self.connector(&mut out, "└─┐", 2);
            for url in members {
                hanging(
                    &mut out,
                    self.width(),
                    &format!("    {}  ", self.paint(Style::Dim, "→")),
                    7,
                    &safe(url),
                    |text| self.paint(Style::Url, text),
                );
            }
        }
        out
    }
}

fn ingress_host(url: &str, suffixes: &[&str]) -> String {
    let parsed = Url::parse(url).ok();
    let host = parsed.as_ref().and_then(Url::host_str).unwrap_or(url);
    suffixes
        .iter()
        .copied()
        .filter(|suffix| {
            host == *suffix
                || host
                    .strip_suffix(suffix)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
        .max_by_key(|suffix| suffix.len())
        .unwrap_or(host)
        .to_owned()
}

fn phase_status(row: &PhaseRow<'_>) -> String {
    match row.state {
        PhaseState::Pending => String::new(),
        PhaseState::Failed => format!("{} failed", safe(row.phase)),
        PhaseState::Cancelled => "cancelled".to_owned(),
        PhaseState::Skipped => "skipped".to_owned(),
        PhaseState::Queued => format!("{} queued", safe(row.phase)),
        PhaseState::Running | PhaseState::Done => {
            safe(row.detail.unwrap_or(row.phase)).into_owned()
        }
    }
}

fn seconds(elapsed: Duration) -> String {
    format!("{:.1}s", elapsed.as_secs_f64())
}

/// Transition tracker for the plain stderr stream.
///
/// Callers may write a single transition as it arrives or supply an ordered
/// snapshot. Repeated states for the same service and phase emit no bytes.
#[derive(Default)]
pub struct ProgressLog {
    previous: HashMap<String, (String, PhaseState)>,
}

impl ProgressLog {
    /// Write one transition if the supplied state differs from the last one.
    ///
    /// # Errors
    ///
    /// Returns the caller-owned writer's I/O error.
    #[implements("FR-048-AC-7")]
    pub fn transition(
        &mut self,
        writer: &mut impl Write,
        service: &str,
        phase: &str,
        state: PhaseState,
        elapsed: Duration,
    ) -> io::Result<()> {
        if self
            .previous
            .get(service)
            .is_some_and(|(old_phase, old_state)| old_phase == phase && *old_state == state)
        {
            return Ok(());
        }
        let mut output = String::new();
        let _ = writeln!(
            output,
            "[T+{}] {}: {} {}",
            seconds(elapsed),
            safe(service),
            safe(phase),
            state.label()
        );
        writer.write_all(output.as_bytes())?;
        self.previous
            .insert(service.to_owned(), (phase.to_owned(), state));
        writer.flush()
    }
}

enum ProgressOutput<'a, W: Write> {
    Terminal(LiveFrame<'a, W>),
    Plain { writer: &'a mut W, log: ProgressLog },
}

/// One live or redirected progress presentation on a diagnostic writer.
///
/// Publish operation snapshots as they arrive. On a terminal, redraw with the
/// latest snapshot and updated elapsed time on an 80 ms tick. The same tick on
/// a pipe emits nothing unless a phase changes.
pub struct ProgressSession<'a, W: Write> {
    renderer: Renderer,
    output: ProgressOutput<'a, W>,
    input_terminal: bool,
    format: DiagnosticsFormat,
    final_errors: Option<&'a Mutex<HashSet<String>>>,
}

impl<'a, W: Write> ProgressSession<'a, W> {
    /// Borrow a diagnostic writer for this operation.
    #[must_use]
    #[implements("FR-048-AC-11")]
    pub fn new(renderer: Renderer, writer: &'a mut W) -> Self {
        let output = if renderer.capabilities.interactive() {
            ProgressOutput::Terminal(LiveFrame::new(writer, renderer.capabilities))
        } else {
            ProgressOutput::Plain {
                writer,
                log: ProgressLog::default(),
            }
        };
        Self {
            renderer,
            output,
            input_terminal: false,
            format: DiagnosticsFormat::Human,
            final_errors: None,
        }
    }

    pub(crate) const fn with_session_policy(
        mut self,
        input_terminal: bool,
        format: DiagnosticsFormat,
        final_errors: &'a Mutex<HashSet<String>>,
    ) -> Self {
        self.input_terminal = input_terminal;
        self.format = format;
        self.final_errors = Some(final_errors);
        self
    }

    /// Yield terminal stderr to a prompt, then repaint the latest snapshot.
    ///
    /// The parent session supplies the input capability. Redirected or
    /// machine stderr leaves interaction unavailable.
    ///
    /// # Errors
    ///
    /// Returns an error from terminal input, output, or mode restoration.
    #[implements("FR-048-AC-12", "FR-051-AC-4")]
    pub fn prompt(
        &mut self,
        prompt: Prompt<'_>,
        latest: PhaseSnapshot<'_>,
    ) -> io::Result<PromptAnswer> {
        let ProgressOutput::Terminal(frame) = &mut self.output else {
            return Ok(PromptAnswer::Cancelled);
        };
        if !self.input_terminal {
            return Ok(PromptAnswer::Cancelled);
        }
        let answer = frame.pause(|writer| self.renderer.terminal_prompt(writer, true, prompt))?;
        frame.draw(&self.renderer.phases(latest))?;
        Ok(answer)
    }

    /// Write a diagnostic above the live view, or in arrival order on a pipe.
    ///
    /// Update the session afterwards to resume the live view.
    ///
    /// # Errors
    ///
    /// Returns the caller's writer error or a serialization error.
    #[implements("FR-048-AC-11")]
    pub fn diagnostic(&mut self, record: Record<'_>) -> io::Result<()> {
        let (renderer, format) = (self.renderer, self.format);
        match &mut self.output {
            ProgressOutput::Terminal(frame) => {
                frame.pause(|writer| write_diagnostic(writer, renderer, format, record))
            }
            ProgressOutput::Plain { writer, .. } => {
                write_diagnostic(*writer, renderer, format, record)
            }
        }
    }

    /// Present the current snapshot as a redraw or a sequence of transitions.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic-writer I/O error.
    #[implements("FR-048-AC-7")]
    #[implements("FR-048-AC-11")]
    pub fn update(&mut self, snapshot: PhaseSnapshot<'_>) -> io::Result<()> {
        match &mut self.output {
            ProgressOutput::Terminal(frame) => frame.draw(&self.renderer.phases(snapshot)),
            ProgressOutput::Plain { writer, log } => {
                for row in snapshot.rows {
                    log.transition(*writer, row.service, row.phase, row.state, snapshot.elapsed)?;
                }
                Ok(())
            }
        }
    }

    /// Publish the final snapshot and release the diagnostic writer.
    ///
    /// A pipe receives each final transition and any final diagnostic. The
    /// caller emits any command result through its existing result stream.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic-writer I/O error.
    #[implements("FR-048-AC-11")]
    pub fn finish(mut self, mut snapshot: PhaseSnapshot<'_>) -> io::Result<()> {
        let key = match snapshot.completion {
            Some(Completion::Diagnostic(record)) if self.final_errors.is_some() => {
                final_error_key(record)
            }
            _ => None,
        };
        if let (Some(reported), Some(key)) = (&self.final_errors, &key)
            && reported
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(key)
        {
            snapshot.completion = None;
        }
        self.update(snapshot)?;
        match self.output {
            ProgressOutput::Terminal(frame) => frame.finish(),
            ProgressOutput::Plain { writer, .. } => {
                if let Some(Completion::Diagnostic(record)) = snapshot.completion {
                    write_diagnostic(writer, self.renderer, self.format, record)?;
                }
                writer.flush()
            }
        }?;
        if let (Some(reported), Some(key)) = (self.final_errors, key) {
            reported
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key);
        }
        Ok(())
    }
}
