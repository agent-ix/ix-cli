// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Listing, aligned table, and registry-driven help views.

use std::time::Duration;

use ix_trace_rs::implements;

use crate::layout::{cells, hanging, line, safe, wrap};
use crate::theme::Style;
use crate::{Completion, FrameStatus, Renderer, Severity};

/// A row in an IX listing.
#[derive(Clone, Copy, Debug)]
pub enum ListingRow<'a> {
    /// Group title.
    Group(&'a str),
    /// An item with an optional secondary description.
    Item(&'a str, Option<&'a str>),
    /// Informational label and its value.
    Info(&'a str, &'a str),
    /// Secondary text.
    Note(&'a str),
}

/// Cell alignment for a table column.
#[derive(Clone, Copy, Debug)]
pub enum Alignment {
    /// Text aligned to the left.
    Left,
    /// Values aligned to the right.
    Right,
}

/// A table's column metadata.
#[derive(Clone, Copy, Debug)]
pub struct Column<'a> {
    /// Column heading.
    pub name: &'a str,
    /// Alignment of body cells.
    pub alignment: Alignment,
}

/// One table and its ordered rows in a framed report.
#[derive(Clone, Copy, Debug)]
pub struct Table<'a> {
    /// Column names and alignment.
    pub columns: &'a [Column<'a>],
    /// Values in each row, in column order.
    pub rows: &'a [&'a [&'a str]],
}

/// A named help item and its description, supplied by the route registry.
#[derive(Clone, Copy, Debug)]
pub struct NamedEntry<'a> {
    /// Command, argument, or flag spelling.
    pub name: &'a str,
    /// Short description.
    pub description: &'a str,
}

/// Ordered kind of a help section.
#[derive(Clone, Copy, Debug)]
pub enum HelpSection<'a> {
    /// Display version.
    Version(&'a str),
    /// Positional arguments.
    Arguments(&'a [NamedEntry<'a>]),
    /// Route flags.
    Flags(&'a [NamedEntry<'a>]),
    /// Global flags.
    GlobalFlags(&'a [NamedEntry<'a>]),
    /// Extended description.
    Description(&'a str),
    /// Command groups.
    Topics(&'a [NamedEntry<'a>]),
    /// Commands and aliases.
    Commands(&'a [NamedEntry<'a>]),
    /// Usage examples.
    Examples(&'a [&'a str]),
}

/// Help metadata for one registered route or namespace.
#[derive(Clone, Copy, Debug)]
pub struct HelpPage<'a> {
    /// Short summary.
    pub summary: &'a str,
    /// Canonical usage line, without the shell prompt.
    pub usage: &'a str,
    /// Applicable sections. The renderer supplies their display order.
    pub sections: &'a [HelpSection<'a>],
}

impl Renderer {
    /// Render a static listing with an optional preflight and completion.
    ///
    /// A failed empty report becomes one diagnostic on a noninteractive stream.
    #[must_use]
    #[implements("FR-048-AC-1")]
    #[implements("FR-048-AC-6")]
    #[implements("FR-048-AC-9")]
    pub fn listing(
        self,
        title: &str,
        status: FrameStatus,
        preflight: &[&str],
        rows: &[ListingRow<'_>],
        completion: Option<Completion<'_>>,
    ) -> String {
        if !self.capabilities.interactive()
            && preflight.is_empty()
            && rows.is_empty()
            && let Some(Completion::Diagnostic(record)) = completion
            && record.severity == Severity::Error
        {
            return self.diagnostic(record);
        }

        let mut out = String::new();
        self.header(&mut out, title, status, Duration::ZERO);
        self.preflight(&mut out, preflight, !rows.is_empty());
        for row in rows {
            self.listing_row(&mut out, *row);
        }
        self.completion(&mut out, completion);
        out
    }

    pub(crate) fn preflight(self, out: &mut String, preflight: &[&str], body: bool) {
        if !preflight.is_empty() || body {
            self.connector(out, "┌─┘", 0);
        }
        for (index, text) in preflight.iter().enumerate() {
            if index > 0 {
                self.connector(out, "|", 0);
            }
            hanging(
                out,
                self.width(),
                &format!("{} ", self.paint(Style::Dim, "•")),
                2,
                &safe(text),
                str::to_owned,
            );
        }
        if !preflight.is_empty() && body {
            self.connector(out, "└─┐", 0);
        }
    }

    fn listing_row(self, out: &mut String, row: ListingRow<'_>) {
        let width = self.width();
        match row {
            ListingRow::Group(text) => {
                out.push('\n');
                hanging(out, width, "", 0, &safe(text), |text| {
                    self.paint(Style::BoldAccent, text)
                });
            }
            ListingRow::Item(name, description) => {
                let name = safe(name);
                let prefix = format!("{} ", self.paint(Style::Accent, "•"));
                if let Some(description) = description {
                    let detail = format!("  — {}", safe(description));
                    if 2 + cells(&name) + cells(&detail) <= width {
                        line(
                            out,
                            0,
                            &format!("{prefix}{name}{}", self.paint(Style::Dim, &detail)),
                        );
                    } else {
                        hanging(out, width, &prefix, 2, &name, str::to_owned);
                        hanging(out, width, "    ", 4, &safe(description), |text| {
                            self.paint(Style::Dim, text)
                        });
                    }
                } else {
                    hanging(out, width, &prefix, 2, &name, str::to_owned);
                }
            }
            ListingRow::Info(name, value) => {
                let prefix = format!("{} ", self.paint(Style::Dim, "·"));
                let name = safe(name);
                let value = safe(value);
                if 4 + cells(&name) + cells(&value) <= width {
                    line(
                        out,
                        0,
                        &format!("{prefix}{}  {value}", self.paint(Style::Dim, &name)),
                    );
                } else {
                    hanging(out, width, &prefix, 2, &name, |text| {
                        self.paint(Style::Dim, text)
                    });
                    hanging(out, width, "    ", 4, &value, str::to_owned);
                }
            }
            ListingRow::Note(text) => {
                hanging(out, width, "    ", 4, &safe(text), |text| {
                    self.paint(Style::Dim, text)
                });
            }
        }
    }

    /// Render one boxed table. Missing cells are rendered empty. If a boxed
    /// layout cannot fit, render each row as a group of labeled values.
    #[must_use]
    #[implements("FR-048-AC-3")]
    pub fn table(self, columns: &[Column<'_>], rows: &[&[&str]]) -> String {
        let mut out = String::new();
        if columns.is_empty() {
            return out;
        }
        let width = self.width();
        let boxed_overhead = columns.len().saturating_mul(3).saturating_add(1);
        let mut widths: Vec<_> = columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let heading_width = cells(&safe(column.name));
                let body_width = rows
                    .iter()
                    .filter_map(|row| row.get(index))
                    .map(|text| cells(&safe(text)))
                    .max()
                    .unwrap_or(0);
                heading_width.max(body_width).clamp(2, width)
            })
            .collect();

        if width.saturating_sub(boxed_overhead) / columns.len() < 2 {
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    out.push('\n');
                }
                for (column, text) in columns
                    .iter()
                    .zip(row.iter().copied().chain(std::iter::repeat("")))
                {
                    let label = format!("{} ", safe(column.name));
                    hanging(
                        &mut out,
                        width,
                        &label,
                        cells(&label),
                        &safe(text),
                        str::to_owned,
                    );
                }
            }
            return out;
        }

        let available = width - boxed_overhead;
        let mut total: usize = widths.iter().sum();
        while total > available {
            if let Some(largest) = widths.iter_mut().max() {
                *largest -= 1;
                total -= 1;
            }
        }

        border(&mut out, &widths, '┌', '┬', '┐');
        let headings: Vec<_> = columns.iter().map(|column| column.name).collect();
        self.table_row(&mut out, columns, &widths, &headings, true);
        border(&mut out, &widths, '├', '┼', '┤');
        for (index, row) in rows.iter().enumerate() {
            if index > 0 {
                border(&mut out, &widths, '├', '┼', '┤');
            }
            self.table_row(&mut out, columns, &widths, row, false);
        }
        border(&mut out, &widths, '└', '┴', '┘');
        out
    }

    /// Render one or more tables inside the common static report frame.
    #[must_use]
    #[implements("FR-048-AC-3")]
    pub fn table_report(
        self,
        title: &str,
        tables: &[Table<'_>],
        completion: Option<Completion<'_>>,
    ) -> String {
        let mut out = String::new();
        let status = match completion {
            Some(Completion::Diagnostic(record)) if record.severity == Severity::Error => {
                FrameStatus::Failed
            }
            _ => FrameStatus::Passed,
        };
        self.header(&mut out, title, status, Duration::ZERO);
        self.preflight(&mut out, &[], !tables.is_empty());
        for table in tables {
            out.push_str(&self.table(table.columns, table.rows));
        }
        self.completion(&mut out, completion);
        out
    }

    fn table_row(
        self,
        out: &mut String,
        columns: &[Column<'_>],
        widths: &[usize],
        row: &[&str],
        heading: bool,
    ) {
        let values: Vec<_> = (0..columns.len())
            .map(|index| safe(row.get(index).copied().unwrap_or("")))
            .collect();
        let wrapped: Vec<_> = values
            .iter()
            .zip(widths)
            .map(|(text, width)| wrap(text, *width))
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(0);
        for index in 0..height {
            out.push('│');
            for ((segments, column), width) in wrapped.iter().zip(columns).zip(widths) {
                let text = segments.get(index).map_or("", std::borrow::Cow::as_ref);
                let padding = " ".repeat(width.saturating_sub(cells(text)));
                out.push(' ');
                if heading {
                    out.push_str(&self.paint(Style::Accent, text));
                    out.push_str(&padding);
                } else {
                    match column.alignment {
                        Alignment::Left => {
                            out.push_str(text);
                            out.push_str(&padding);
                        }
                        Alignment::Right => {
                            out.push_str(&padding);
                            out.push_str(text);
                        }
                    }
                }
                out.push_str(" │");
            }
            out.push('\n');
        }
    }

    /// Render plain help from the caller's static route metadata.
    #[must_use]
    #[implements("FR-048-AC-5")]
    pub fn help(self, page: HelpPage<'_>) -> String {
        let mut out = String::new();
        let width = self.width();
        hanging(&mut out, width, "", 0, &safe(page.summary), str::to_owned);
        let mut sections: Vec<_> = page.sections.iter().collect();
        sections.sort_unstable_by_key(|section| section.order());
        if let Some(HelpSection::Version(version)) = sections.first() {
            help_text(&mut out, width, "VERSION", version);
        }
        out.push_str("\nUSAGE\n");
        hanging(&mut out, width, "  $ ", 4, &safe(page.usage), str::to_owned);
        for section in sections {
            match section {
                HelpSection::Version(_) => {}
                HelpSection::Description(text) => help_text(&mut out, width, "DESCRIPTION", text),
                HelpSection::Arguments(entries) => {
                    self.help_entries(&mut out, "ARGUMENTS", entries)
                }
                HelpSection::Flags(entries) => self.help_entries(&mut out, "FLAGS", entries),
                HelpSection::GlobalFlags(entries) => {
                    self.help_entries(&mut out, "GLOBAL FLAGS", entries)
                }
                HelpSection::Topics(entries) => self.help_entries(&mut out, "TOPICS", entries),
                HelpSection::Commands(entries) => self.help_entries(&mut out, "COMMANDS", entries),
                HelpSection::Examples(examples) if !examples.is_empty() => {
                    out.push_str("\nEXAMPLES\n");
                    for example in *examples {
                        hanging(&mut out, width, "  ", 2, &safe(example), str::to_owned);
                    }
                }
                HelpSection::Examples(_) => {}
            }
        }
        out
    }

    fn help_entries(self, out: &mut String, title: &str, entries: &[NamedEntry<'_>]) {
        if entries.is_empty() {
            return;
        }
        out.push('\n');
        line(out, 0, title);
        let name_width = entries
            .iter()
            .map(|entry| cells(&safe(entry.name)))
            .max()
            .unwrap_or(0);
        let description_column = name_width + 4;
        for entry in entries {
            let name = safe(entry.name);
            let description = safe(entry.description);
            if self.width().saturating_sub(description_column) < 16 {
                hanging(out, self.width(), "  ", 2, &name, str::to_owned);
                hanging(out, self.width(), "    ", 4, &description, str::to_owned);
            } else {
                let prefix = format!(
                    "  {name}{}",
                    " ".repeat(description_column - 2 - cells(&name))
                );
                hanging(
                    out,
                    self.width(),
                    &prefix,
                    description_column,
                    &description,
                    str::to_owned,
                );
            }
        }
    }
}

impl HelpSection<'_> {
    const fn order(self) -> u8 {
        match self {
            Self::Version(_) => 0,
            Self::Arguments(_) => 1,
            Self::Flags(_) => 2,
            Self::GlobalFlags(_) => 3,
            Self::Description(_) => 4,
            Self::Topics(_) => 5,
            Self::Commands(_) => 6,
            Self::Examples(_) => 7,
        }
    }
}

fn help_text(out: &mut String, width: usize, title: &str, text: &str) {
    out.push('\n');
    line(out, 0, title);
    hanging(out, width, "  ", 2, &safe(text), str::to_owned);
}

fn border(out: &mut String, widths: &[usize], left: char, divider: char, right: char) {
    out.push(left);
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            out.push(divider);
        }
        out.extend(std::iter::repeat_n('─', width + 2));
    }
    out.push(right);
    out.push('\n');
}
