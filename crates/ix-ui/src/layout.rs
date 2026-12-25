// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Display-cell measurement and safe text layout shared by all views.

use std::borrow::Cow;
use std::fmt::Write as _;
use unicode_width::UnicodeWidthStr;

pub(crate) fn cells(text: &str) -> usize {
    text.width()
}

fn display_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

pub(crate) fn safe(text: &str) -> Cow<'_, str> {
    if !text.chars().any(display_control) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if display_control(ch) {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

pub(crate) fn wrap(text: &str, width: usize) -> Vec<Cow<'_, str>> {
    if cells(text) <= width {
        return vec![Cow::Borrowed(text)];
    }
    textwrap::wrap(text, width.max(2))
}

pub(crate) fn line(out: &mut String, indent: usize, text: &str) {
    let _ = writeln!(out, "{:indent$}{text}", "");
}

/// Keeps a prefix and continuation attached when the terminal is wide enough.
pub(crate) fn hanging(
    out: &mut String,
    width: usize,
    prefix: &str,
    plain_prefix: usize,
    text: &str,
    style: impl Fn(&str) -> String,
) {
    if plain_prefix >= width.saturating_sub(1) {
        line(out, 0, prefix.trim_end());
        for segment in wrap(text, width) {
            line(out, 0, &style(&segment));
        }
        return;
    }
    for (index, segment) in wrap(text, width - plain_prefix).iter().enumerate() {
        let rendered = style(segment);
        if index == 0 {
            let _ = writeln!(out, "{prefix}{rendered}");
        } else {
            line(out, plain_prefix, &rendered);
        }
    }
}
