// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exercise the reusable UI through its public rendering and input surfaces.

#![forbid(unsafe_code)]
#![allow(clippy::panic, reason = "an impossible fixture state fails the test")]

use std::io::{self, Write};
use std::time::Duration;

use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::trace;
use ix_ui::{
    Alignment, Background, Capabilities, Choice, Column, Completion, DiagnosticFields, FrameStatus,
    HelpPage, HelpSection, Key, ListingRow, NamedEntry, PhaseRow, PhaseSnapshot, PhaseState,
    ProgressLog, ProgressSession, Prompt, PromptAnswer, PromptKind, Record, Renderer, Table,
    TerminalSession, Theme,
};
use unicode_width::UnicodeWidthStr;

fn plain(width: usize) -> Renderer {
    Renderer::new(
        Capabilities::new(width, true, true, false),
        Theme::Dark,
        None,
    )
}

fn tap_list(renderer: Renderer) -> String {
    renderer.listing(
        "ix elements tap list",
        FrameStatus::Passed,
        &[],
        &[ListingRow::Item("github.com/agent-ix", Some("(root)"))],
        Some(Completion::Success("1 tap configured.")),
    )
}

#[test]
#[trace("FR-048-AC-1")]
fn listing_uses_the_pinned_frame() {
    assert_eq!(
        tap_list(plain(80)),
        "  ⊙  [ ix elements tap list ]\n┌─┘\n• github.com/agent-ix  — (root)\n\n✧ 1 tap configured.\n"
    );
    assert_eq!(
        plain(80).listing(
            "ix elements tap list",
            FrameStatus::Passed,
            &[],
            &[],
            Some(Completion::Success("No taps.")),
        ),
        "  ⊙  [ ix elements tap list ]\n\n✧ No taps.\n",
    );
}

#[test]
#[trace("FR-048-AC-9")]
fn standalone_consumer_renders_each_shared_view() {
    let renderer = plain(80);
    assert!(tap_list(renderer).ends_with("✧ 1 tap configured.\n"));
    assert_eq!(
        renderer.help(HelpPage {
            summary: "IX",
            usage: "ix app",
            sections: &[]
        }),
        "IX\n\nUSAGE\n  $ ix app\n",
    );
    assert_eq!(
        renderer.diagnostic(Record::error("fixture", "Unavailable.").with_fields(
            DiagnosticFields {
                remedy: Some("ix --help"),
                ..DiagnosticFields::default()
            },
        )),
        "⊗ Unavailable.\n  Try: ix --help\n",
    );
    assert_eq!(
        renderer.phases(PhaseSnapshot {
            title: "ix app",
            status: FrameStatus::Passed,
            preflight: &[],
            rows: &[],
            elapsed: Duration::ZERO,
            completion: None,
        }),
        "  ⊙  [ ix app ]\n┌─┘\n  • elapsed 0.0s · 0/0 ready\n",
    );
}

#[test]
#[trace("FR-048-AC-2")]
#[trace("FR-048-AC-7")]
fn theme_resolves_against_each_surface_and_preserves_layout() {
    let tty = Capabilities::new(80, true, false, false);
    let dark = Renderer::new(tty, Theme::Dark, Some(Background::Light));
    let light = Renderer::new(tty, Theme::Light, Some(Background::Dark));
    let dark_output = tap_list(dark);
    let light_output = tap_list(light);
    assert!(dark_output.contains("\x1b[36m•\x1b[0m"));
    assert!(dark_output.contains("\x1b[90m[\x1b[0m"));
    assert!(dark_output.contains("\x1b[2m┌─┘\x1b[0m"));
    assert!(light_output.contains("\x1b[38;5;30m•\x1b[0m"));
    assert!(light_output.contains("\x1b[38;5;240m[\x1b[0m"));
    assert_eq!(
        light_output,
        tap_list(Renderer::new(tty, Theme::Auto, Some(Background::Light)))
    );
    assert_eq!(dark_output, tap_list(Renderer::new(tty, Theme::Auto, None)));
    assert_eq!(
        dark_output,
        tap_list(Renderer::new(tty, Theme::Auto, Some(Background::Dark)))
    );
    for renderer in [dark, light] {
        assert!(
            renderer
                .diagnostic(Record::error("test", "Denied."))
                .contains("\x1b[38;5;167m")
        );
    }
    assert!(
        dark.diagnostic(Record::warning("test", "Degraded."))
            .contains("\x1b[33m")
    );
    assert!(
        light
            .diagnostic(Record::warning("test", "Degraded."))
            .contains("\x1b[38;5;94m")
    );
    for capabilities in [
        Capabilities::new(80, false, false, false),
        Capabilities::new(80, true, true, false),
        Capabilities::new(80, true, false, true),
    ] {
        assert_eq!(
            tap_list(Renderer::new(capabilities, Theme::Light, None)),
            tap_list(plain(80))
        );
    }
}

#[test]
#[trace("FR-048-AC-3")]
fn table_borders_and_numeric_values_align_in_display_cells() {
    let columns = [
        Column {
            name: "NAMESPACE",
            alignment: Alignment::Left,
        },
        Column {
            name: "NAME",
            alignment: Alignment::Left,
        },
        Column {
            name: "PHASE",
            alignment: Alignment::Left,
        },
        Column {
            name: "RESTARTS",
            alignment: Alignment::Right,
        },
    ];
    let rows: &[&[&str]] = &[
        &["agent-ix", "界-monitor", "Failed", "2"],
        &["default", "e\u{301}-monitor", "Pending", "12"],
    ];
    let node_columns = ["NAME", "ROLE", "STATUS", "AGE"].map(|name| Column {
        name,
        alignment: Alignment::Left,
    });
    let nodes: &[&[&str]] = &[
        &["界-control", "control-plane", "Ready", "1d"],
        &["e\u{301}-worker", "worker", "NotReady", "5m"],
    ];
    for width in [80, 40] {
        let report = plain(width).table_report(
            "ix local cluster status",
            &[
                Table {
                    columns: &node_columns,
                    rows: nodes,
                },
                Table {
                    columns: &columns,
                    rows,
                },
            ],
            None,
        );
        assert!(
            report.contains("Ready") && report.contains("NotReady"),
            "{report}"
        );
        let header = report
            .lines()
            .find(|line| line.contains("ROLE"))
            .unwrap_or_default();
        assert!(
            ["NAME", "ROLE", "STATUS", "AGE"]
                .iter()
                .all(|name| header.contains(name)),
            "{report}"
        );
        assert_eq!(
            report
                .lines()
                .filter(|line| line.starts_with('┌') && line.ends_with('┐'))
                .count(),
            2
        );
        assert!(report.lines().all(|line| line.width() <= width));
        let table = plain(width).table(&columns, rows);
        assert!(table.lines().all(|line| line.width() <= width));
        assert!(table.contains("界"));
        assert!(table.contains("e\u{301}"));
        let lines = table
            .lines()
            .filter(|line| line.starts_with('│'))
            .collect::<Vec<_>>();
        let border_positions = |line: &str| {
            line.match_indices('│')
                .map(|(i, _)| line.get(..i).unwrap_or("").width())
                .collect::<Vec<_>>()
        };
        assert!(!lines.is_empty(), "no lines at width {width}");
        assert!(lines.windows(2).all(|pair| matches!(pair, [first, second] if border_positions(first) == border_positions(second))));
        let numeric_positions = table
            .lines()
            .filter_map(|line| line.find("2 │").and_then(|i| line.get(..i)))
            .map(UnicodeWidthStr::width)
            .collect::<Vec<_>>();
        assert_eq!(numeric_positions.len(), 2);
        assert!(
            numeric_positions
                .windows(2)
                .all(|pair| matches!(pair, [left, right] if left == right))
        );
    }
}

#[test]
#[trace("FR-048-AC-3")]
fn stacked_table_wraps_the_label_before_writing_the_value() {
    let heading = "primary_identifier_with_45_columns_ABCDEFGHIJ";
    let columns = [
        Column {
            name: heading,
            alignment: Alignment::Left,
        },
        Column {
            name: "COUNT",
            alignment: Alignment::Right,
        },
    ];
    let output = plain(9).table(&columns, &[&["wide界value", "12"]]);
    assert!(output.lines().all(|line| line.width() <= 9), "{output}");
    assert_eq!(
        output
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect::<String>(),
        format!("{heading}wide界valueCOUNT12"),
    );
}

fn row<'a>(service: &'a str, state: PhaseState, detail: Option<&'a str>) -> PhaseRow<'a> {
    PhaseRow {
        service,
        name: service,
        phase: "install",
        state,
        detail,
        elapsed: Some(Duration::from_millis(12_100)),
        ready: state == PhaseState::Done,
    }
}

#[test]
#[trace("FR-048-AC-4")]
fn progress_renders_aligned_rows_and_one_failure_summary() {
    let elapsed = Duration::from_millis(12_100);
    let states = [
        row("auth", PhaseState::Queued, None),
        row("界-worker", PhaseState::Running, Some("1/2")),
    ];
    let snapshot = PhaseSnapshot {
        title: "ix local up · auth",
        status: FrameStatus::Running,
        preflight: &["Loading Helm charts from ghcr.io", "Starting app auth."],
        rows: &states,
        elapsed,
        completion: None,
    };
    let output = plain(80).phases(snapshot);
    assert!(output.contains("[ ix local up · auth ]"));
    assert!(output.contains("Loading Helm charts from ghcr.io\n|\n"));
    let rows: Vec<_> = output
        .lines()
        .filter(|line| line.ends_with("12.1s"))
        .collect();
    let [queued, running] = rows.as_slice() else {
        panic!("expected two service rows, got {rows:?}");
    };
    let column = |line: &str, text| {
        line.find(text)
            .and_then(|i| line.get(..i))
            .map(UnicodeWidthStr::width)
    };
    assert_eq!(column(queued, "auth"), Some(4));
    assert_eq!(column(running, "界-worker"), Some(4));
    assert_eq!(column(queued, "install queued"), column(running, "1/2"));
    assert_eq!(queued.width(), 80);
    assert_eq!(running.width(), 80);
    assert_ne!(
        output,
        plain(80).phases(PhaseSnapshot {
            elapsed: elapsed + Duration::from_millis(240),
            ..snapshot
        })
    );

    let done = [
        row("auth", PhaseState::Done, Some("1/1")),
        row("界-worker", PhaseState::Done, Some("2/2")),
    ];
    assert!(
        plain(80)
            .phases(PhaseSnapshot {
                status: FrameStatus::Passed,
                rows: &done,
                ..snapshot
            })
            .contains("elapsed 12.1s · 2/2 ready")
    );
    let failed = [row("auth", PhaseState::Failed, Some("Chart unavailable."))];
    let failure = plain(80).phases(PhaseSnapshot {
        status: FrameStatus::Failed,
        rows: &failed,
        completion: Some(Completion::Diagnostic(Record::error(
            "deploy",
            "1 service failed",
        ))),
        ..snapshot
    });
    assert!(failure.starts_with("  ⊗  [ ix local up · auth ]\n"));
    assert!(failure.contains("\n      Chart unavailable.\n"));
    assert_eq!(failure.matches("1 service failed").count(), 1);
}

#[test]
#[trace("FR-048-AC-4")]
fn ingress_groups_preserve_order_and_match_on_label_boundaries() {
    let urls = [
        "https://auth.apps.dev.ix",
        "https://auth.dev.ix",
        "https://worker.apps.dev.ix",
        "https://other-apps.dev.ix",
    ];
    assert_eq!(
        plain(80).ingress(&urls, &["dev.ix", "apps.dev.ix"]),
        concat!(
            "  ◎ Ingress · apps.dev.ix\n  └─┐\n",
            "    →  https://auth.apps.dev.ix\n    →  https://worker.apps.dev.ix\n",
            "\n  ◎ Ingress · dev.ix\n  └─┐\n",
            "    →  https://auth.dev.ix\n    →  https://other-apps.dev.ix\n",
        ),
    );
}

#[test]
#[trace("FR-048-AC-5")]
fn help_preserves_registry_order_and_hanging_descriptions() {
    let commands = [
        NamedEntry {
            name: "local cluster down",
            description: "Destroy the local kind cluster with two-stage confirmation.",
        },
        NamedEntry {
            name: "local cluster refresh-cert",
            description: "Reissue the local cluster certificate.",
        },
    ];
    let page = HelpPage {
        summary: "Manage the local cluster.",
        usage: "ix local cluster COMMAND",
        sections: &[
            HelpSection::Commands(&commands),
            HelpSection::Version("0.1.0"),
        ],
    };
    let wide = plain(80).help(page);
    assert!(
        wide.contains("\nVERSION\n  0.1.0\n\nUSAGE\n  $ ix local cluster COMMAND\n\nCOMMANDS\n")
    );
    assert!(wide.contains("\n  local cluster down          Destroy"));
    assert!(wide.contains("\n                              confirmation."));
    let narrow = plain(40).help(page);
    assert!(narrow.contains("\n  local cluster refresh-cert\n    Reissue the local cluster"));
    assert!(narrow.lines().all(|line| line.width() <= 40));
}

#[test]
#[trace("FR-048-AC-6")]
fn diagnostics_keep_one_cause_and_escape_display_controls() {
    let record = Record::error("tap", "Cannot remove the root tap 'github.com/agent-ix'.");
    let tty = plain(80);
    let pipe = Renderer::new(
        Capabilities::new(80, false, false, false),
        Theme::Auto,
        None,
    );
    let view = |renderer: Renderer| {
        renderer.listing(
            "ix elements tap remove",
            FrameStatus::Failed,
            &[],
            &[],
            Some(Completion::Diagnostic(record)),
        )
    };
    assert_eq!(
        view(tty),
        "  ⊗  [ ix elements tap remove ]\n\n⊗ Cannot remove the root tap 'github.com/agent-ix'.\n"
    );
    assert_eq!(
        view(pipe),
        "error: Cannot remove the root tap 'github.com/agent-ix'.\n"
    );
    let diagnostic = tty.diagnostic(
        Record::error("command_not_found", "Unknown command \x1b[J").with_fields(
            DiagnosticFields {
                remedy: Some("ix local init"),
                ..DiagnosticFields::default()
            },
        ),
    );
    assert_eq!(
        diagnostic,
        "⊗ Unknown command \\u{1b}[J\n  Try: ix local init\n"
    );
}

#[test]
#[trace("FR-048-AC-7")]
fn plain_progress_emits_each_transition_once() -> io::Result<()> {
    let mut sink = Vec::new();
    let mut log = ProgressLog::default();
    for state in [PhaseState::Running, PhaseState::Running, PhaseState::Done] {
        log.transition(
            &mut sink,
            "auth",
            "install",
            state,
            Duration::from_millis(1200),
        )?;
    }
    assert_eq!(
        sink,
        b"[T+1.2s] auth: install running\n[T+1.2s] auth: install done\n"
    );
    Ok(())
}

#[test]
#[trace("FR-048-AC-12")]
fn final_errors_compare_typed_records_across_progress_and_direct_reports() -> io::Result<()> {
    let first = Record::error("fixture", "Service unavailable.").with_fields(DiagnosticFields {
        subject: Some("first-service"),
        ..DiagnosticFields::default()
    });
    let second = first.with_fields(DiagnosticFields {
        subject: Some("second-service"),
        ..first.fields
    });
    let mut sink = Vec::new();
    let mut session = TerminalSession::new(&mut sink, plain(80), DiagnosticsFormat::Json, false);
    let finish = PhaseSnapshot {
        title: "ix up",
        status: FrameStatus::Failed,
        preflight: &[],
        rows: &[],
        elapsed: Duration::ZERO,
        completion: Some(Completion::Diagnostic(first)),
    };
    session.progress().finish(finish)?;
    session.final_diagnostic(first)?;
    session.final_diagnostic(second)?;
    session.progress().finish(finish)?;
    let text = String::from_utf8(sink).map_err(io::Error::other)?;
    assert_eq!(text.lines().count(), 2, "{text}");
    assert_eq!(text.matches("\"subject\":\"first-service\"").count(), 1);
    assert_eq!(text.matches("\"subject\":\"second-service\"").count(), 1);
    Ok(())
}

#[test]
#[trace("FR-048-AC-12")]
fn a_shared_session_writes_in_turn_and_remembers_delivered_errors() -> io::Result<()> {
    let nested_failure = Record::error("fixture", "The nested operation failed.");
    let mut sink = Vec::new();
    let mut session = TerminalSession::new(&mut sink, plain(80), DiagnosticsFormat::Json, false);
    session.share(|outer, nested| -> io::Result<()> {
        outer.diagnostic(Record::warning("first", "The operation started."))?;
        nested.final_diagnostic(nested_failure)?;
        outer.diagnostic(Record::warning("last", "The operation ended."))
    })?;
    session.final_diagnostic(nested_failure)?;
    let text = String::from_utf8(sink).map_err(io::Error::other)?;
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 3, "{text}");
    for (line, expected) in lines.iter().zip(["first", "fixture", "last"]) {
        assert!(line.contains(expected), "{line}");
    }
    Ok(())
}

#[test]
#[trace("FR-048-AC-11")]
fn progress_session_replaces_its_frame_and_restores_the_cursor() -> io::Result<()> {
    let active = [row("auth", PhaseState::Running, None)];
    let running = PhaseSnapshot {
        title: "ix local up · auth",
        status: FrameStatus::Running,
        preflight: &[],
        rows: &active,
        elapsed: Duration::ZERO,
        completion: None,
    };
    let done = [row("auth", PhaseState::Done, Some("1/1"))];
    let final_snapshot = PhaseSnapshot {
        status: FrameStatus::Passed,
        rows: &done,
        completion: Some(Completion::Success("Ready.")),
        ..running
    };
    let mut sink = Vec::new();
    let mut session = ProgressSession::new(plain(80), &mut sink);
    session.update(running)?;
    session.update(PhaseSnapshot {
        elapsed: Duration::from_millis(80),
        ..running
    })?;
    session.finish(final_snapshot)?;
    let screen = String::from_utf8_lossy(&sink);
    assert_eq!(screen.matches("\x1b[?25l").count(), 1);
    assert_eq!(screen.matches("\x1b[4A\x1b[J").count(), 2);
    assert!(screen.contains("⠋"));
    assert!(screen.contains("⠙"));
    assert!(screen.ends_with("✧ Ready.\r\n\x1b[?25h"));

    let capabilities = Capabilities::new(80, true, true, false).with_cursor_visible(false);
    sink.clear();
    ProgressSession::new(Renderer::new(capabilities, Theme::Dark, None), &mut sink)
        .finish(final_snapshot)?;
    assert!(!String::from_utf8_lossy(&sink).contains("\x1b[?25"));

    let mut failing = FlushFailsOnce::default();
    let mut session = ProgressSession::new(plain(80), &mut failing);
    let Err(error) = session.update(running) else {
        return Err(io::Error::other("first display flush must fail"));
    };
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(session.update(running).is_err());
    drop(session);
    assert!(failing.bytes.ends_with(b"\x1b[?25h"));
    Ok(())
}

#[test]
#[trace("FR-048-AC-4")]
fn terminal_redraws_replace_the_viewport_through_failed_completion() -> io::Result<()> {
    let mut wire = Vec::new();
    let renderer = plain(80);
    {
        let mut session = ProgressSession::new(renderer, &mut wire);
        for (step, state) in [
            PhaseState::Pending,
            PhaseState::Queued,
            PhaseState::Running,
            PhaseState::Done,
            PhaseState::Failed,
        ]
        .into_iter()
        .enumerate()
        {
            let rows = [row(
                "auth",
                state,
                (state == PhaseState::Failed).then_some("Chart unavailable."),
            )];
            let snapshot = PhaseSnapshot {
                title: "ix local up · auth",
                status: if state == PhaseState::Failed {
                    FrameStatus::Failed
                } else {
                    FrameStatus::Running
                },
                preflight: &["Loading Helm charts from ghcr.io"],
                rows: &rows,
                elapsed: Duration::from_millis(u64::try_from(step).map_err(io::Error::other)? * 80),
                completion: None,
            };
            if state == PhaseState::Failed {
                session.finish(PhaseSnapshot {
                    completion: Some(Completion::Diagnostic(Record::error(
                        "deploy",
                        "1 service failed",
                    ))),
                    ..snapshot
                })?;
                break;
            }
            session.update(snapshot)?;
        }
    }
    let wire = String::from_utf8(wire).map_err(io::Error::other)?;
    let visible = apply_redraws(&wire)?;
    let [pending, queued, running, done, failed] = visible.as_slice() else {
        return Err(io::Error::other("expected five terminal frames"));
    };
    for screen in &visible {
        assert_eq!(screen.matches("[ ix local up · auth ]").count(), 1);
        assert_eq!(
            screen
                .lines()
                .next()
                .and_then(|line| line.find('['))
                .map(|byte| screen.get(..byte).unwrap_or_default().width()),
            Some(5)
        );
        assert_eq!(
            screen.matches("Loading Helm charts from ghcr.io").count(),
            1
        );
    }
    assert!(pending.contains("  · auth"));
    assert!(queued.contains("  ⏳auth"));
    assert!(running.contains("  ⠹ auth"));
    assert!(done.contains("  • auth"));
    assert!(failed.contains("  ○ auth") && failed.contains("      Chart unavailable."));
    assert_eq!(failed.matches("1 service failed").count(), 1);
    assert!(wire.ends_with("\x1b[?25h"));
    Ok(())
}

fn apply_redraws(transcript: &str) -> io::Result<Vec<String>> {
    let stripped = transcript.replace("\x1b[?25l", "").replace("\x1b[?25h", "");
    let mut screen = Vec::new();
    let mut redraws = stripped.split("\x1b[J").peekable();
    while let Some(frame) = redraws.next() {
        if redraws.peek().is_some() {
            let (contents, movement) = frame
                .rsplit_once("\r\x1b[")
                .ok_or_else(|| io::Error::other("clear requires an upward cursor move"))?;
            let rows = movement
                .strip_suffix('A')
                .and_then(|count| count.parse().ok());
            assert_eq!(rows, Some(contents.lines().count()), "{frame:?}");
            screen.push(contents.to_owned());
        } else {
            screen.push(frame.to_owned());
        }
    }
    Ok(screen)
}

#[derive(Default)]
struct FlushFailsOnce {
    failed: bool,
    bytes: Vec<u8>,
}

impl Write for FlushFailsOnce {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failed {
            Ok(())
        } else {
            self.failed = true;
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
}

fn drive(
    prompt: Prompt<'_>,
    keys: impl IntoIterator<Item = Key>,
) -> io::Result<(PromptAnswer, String)> {
    let mut keys = keys.into_iter();
    let mut sink = Vec::new();
    let answer = plain(80).prompt(&mut sink, true, prompt, || {
        keys.next()
            .ok_or_else(|| io::Error::other("ran out of fixture keys"))
    })?;
    Ok((answer, String::from_utf8_lossy(&sink).into_owned()))
}

#[test]
#[trace("FR-048-AC-8")]
fn destructive_confirmation_input_defaults_to_decline_and_skips_pipes() -> io::Result<()> {
    let prompt = Prompt {
        message: "Delete kind cluster 'ix'?",
        hint: None,
        kind: PromptKind::Confirm(false),
    };
    let (answer, transcript) = drive(prompt, [Key::Enter])?;
    assert!(matches!(answer, PromptAnswer::Declined));
    assert!(transcript.contains("? Delete kind cluster 'ix'?\r\n › (y/N)\r\n"));
    assert!(transcript.ends_with("\x1b[?25h"));
    let (answer, _) = drive(prompt, [Key::Cancel])?;
    assert!(matches!(answer, PromptAnswer::Cancelled));
    let mut untouched = Vec::new();
    let answer = plain(80).prompt(&mut untouched, false, prompt, || {
        Err(io::Error::other("unexpected read"))
    })?;
    assert_eq!(untouched, b"");
    assert!(matches!(answer, PromptAnswer::Cancelled));
    Ok(())
}

#[test]
#[trace("FR-048-AC-13")]
fn a_machine_result_leaves_a_plain_confirmation_on_the_terminal() -> io::Result<()> {
    const CONFIRM: Prompt<'_> = Prompt {
        message: "Install and trust the listed artifacts?",
        hint: None,
        kind: PromptKind::Confirm(false),
    };
    let surface = |capabilities| Renderer::new(capabilities, Theme::Dark, None);
    let terminal = surface(Capabilities::new(80, true, false, true));
    for (key, expected, shown) in [
        (Key::Char('y'), PromptAnswer::Confirmed, "Yes"),
        (Key::Enter, PromptAnswer::Declined, "No"),
        (Key::Cancel, PromptAnswer::Cancelled, "«cancelled»"),
    ] {
        // The first key answers nothing and must draw nothing.
        let mut keys = [Key::Up, key].into_iter();
        let mut screen = Vec::new();
        let answer = terminal.prompt(&mut screen, true, CONFIRM, || {
            keys.next()
                .ok_or_else(|| io::Error::other("ran out of fixture keys"))
        })?;
        assert!(answer == expected, "{shown}");
        assert_eq!(
            String::from_utf8_lossy(&screen),
            format!("? {}\r\n › (y/N)\r\n › {shown}\r\n", CONFIRM.message)
        );
    }

    let text = Prompt {
        kind: PromptKind::Text { masked: false },
        ..CONFIRM
    };
    let pipe = surface(Capabilities::new(80, false, false, true));
    let mut untouched = Vec::new();
    for (renderer, input_terminal, prompt) in [
        (terminal, false, CONFIRM),
        (terminal, true, text),
        (pipe, true, CONFIRM),
    ] {
        let answer = renderer.prompt(&mut untouched, input_terminal, prompt, || {
            Err(io::Error::other("unexpected read"))
        })?;
        assert!(answer == PromptAnswer::Cancelled);
    }
    let interactive = surface(Capabilities::new(80, true, false, false));
    let mut session =
        TerminalSession::new(&mut untouched, interactive, DiagnosticsFormat::Json, true)
            .with_machine_result();
    assert!(session.prompt(CONFIRM)? == PromptAnswer::Cancelled);
    assert_eq!(untouched, b"");
    Ok(())
}

#[test]
#[trace("FR-048-AC-10")]
fn prompt_focus_and_mask_preserve_layout_and_redaction() -> io::Result<()> {
    let choices = [
        Choice {
            label: "First",
            hint: None,
        },
        Choice {
            label: "Second",
            hint: None,
        },
    ];
    let selection = Prompt {
        message: "Select",
        hint: None,
        kind: PromptKind::Select {
            choices: &choices,
            default: Some(0),
        },
    };
    let (answer, screen) = drive(selection, [Key::Down, Key::Enter])?;
    assert!(matches!(answer, PromptAnswer::Choice(1)));
    assert!(screen.contains("› First\r\n  Second\r\n"));
    assert!(screen.contains("  First\r\n› Second\r\n"));
    let multi = Prompt {
        kind: PromptKind::MultiSelect {
            choices: &choices,
            defaults: &[],
            required: true,
        },
        ..selection
    };
    let (answer, screen) = drive(multi, [Key::Enter, Key::Char(' '), Key::Enter])?;
    assert!(matches!(answer, PromptAnswer::Choices(selected) if selected == [0]));
    assert!(screen.contains("› [ ] First"));
    assert!(screen.contains("› [•] First"));
    assert!(screen.contains("Select at least one option."));
    let password = Prompt {
        message: "Password",
        hint: None,
        kind: PromptKind::Text { masked: true },
    };
    let sentinel = "fixture-only-secret";
    let (answer, screen) = drive(
        password,
        sentinel.chars().map(Key::Char).chain([Key::Enter]),
    )?;
    let PromptAnswer::Masked(secret) = answer else {
        return Err(io::Error::other("expected protected input"));
    };
    assert_eq!(secret.into_string()?, sentinel);
    assert!(!screen.contains(sentinel));
    assert!(screen.ends_with("? Password ••••••••\r\n\x1b[?25h"));
    let (_, cancelled) = drive(password, [Key::Char('x'), Key::Cancel])?;
    assert!(cancelled.ends_with("? Password «cancelled»\r\n\x1b[?25h"));
    Ok(())
}

#[test]
#[trace("FR-048-AC-11")]
fn diagnostics_stay_above_a_resumed_view_and_keep_arrival_order_on_a_pipe() -> io::Result<()> {
    let rows = [row("auth", PhaseState::Running, None)];
    let running = PhaseSnapshot {
        title: "ix local up · auth",
        status: FrameStatus::Running,
        preflight: &[],
        rows: &rows,
        elapsed: Duration::ZERO,
        completion: None,
    };
    let done = [row("auth", PhaseState::Done, None)];
    let finished = PhaseSnapshot {
        status: FrameStatus::Passed,
        rows: &done,
        ..running
    };
    for interactive in [true, false] {
        let renderer = Renderer::new(
            Capabilities::new(80, interactive, false, false),
            Theme::Dark,
            None,
        );
        let mut sink = Vec::new();
        let mut session = ProgressSession::new(renderer, &mut sink);
        session.update(running)?;
        session.diagnostic(Record::warning("fixture", "Image is stale."))?;
        session.finish(finished)?;
        let screen = String::from_utf8_lossy(&sink);
        assert_eq!(screen.matches("Image is stale.").count(), 1, "{screen}");
        let position = |text: &str| screen.rfind(text);
        assert!(position("Image is stale.") < position("auth"), "{screen}");
        if interactive {
            // The cleared region holds only the frame that preceded the diagnostic.
            let clears = screen.match_indices("\x1b[J").map(|(index, _)| index);
            assert!(clears.max() < position("Image is stale."), "{screen}");
            assert!(screen.ends_with("\x1b[?25h"), "{screen}");
        }
    }
    Ok(())
}
