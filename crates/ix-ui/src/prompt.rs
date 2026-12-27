// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared confirm, text, masked and choice prompts.

use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, poll, read};
use ix_trace_rs::implements;
use unicode_segmentation::UnicodeSegmentation;
use zeroize::{Zeroize, Zeroizing};

use crate::layout::{hanging, safe};
use crate::terminal::RawMode;
use crate::theme::Style;
use crate::{LiveFrame, Renderer};

const MAX_TEXT_BYTES: usize = 16 * 1024;

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;

/// A selectable option. Answers return indices into the caller's slice.
#[derive(Clone, Copy, Debug)]
pub struct Choice<'a> {
    /// The label shown in the terminal.
    pub label: &'a str,
    /// Optional contextual hint.
    pub hint: Option<&'a str>,
}

/// The input expected by a prompt.
#[derive(Clone, Copy, Debug)]
pub enum PromptKind<'a> {
    /// Yes/No confirmation with an explicit default.
    Confirm(bool),
    /// Free text, masked while entered when requested.
    Text {
        /// Display bullets in place of the input.
        masked: bool,
    },
    /// Select a single option.
    Select {
        /// Available options in display order.
        choices: &'a [Choice<'a>],
        /// Preferred initial focus, if present.
        default: Option<usize>,
    },
    /// Select zero or more options.
    MultiSelect {
        /// Available options in display order.
        choices: &'a [Choice<'a>],
        /// Initially selected option indices.
        defaults: &'a [usize],
        /// Require at least one selection.
        required: bool,
    },
}

/// One prompt presented by the command.
#[derive(Clone, Copy, Debug)]
pub struct Prompt<'a> {
    /// Visible question.
    pub message: &'a str,
    /// Optional explanatory hint.
    pub hint: Option<&'a str>,
    /// Interaction mode.
    pub kind: PromptKind<'a>,
}

/// Normalized input events, also useful with injected terminal input.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Key {
    /// Enter or Return.
    Enter,
    /// Escape, Ctrl-C or end of input.
    Cancel,
    /// Move to the previous choice.
    Up,
    /// Move to the next choice.
    Down,
    /// Delete the last grapheme.
    Backspace,
    /// User input.
    Char(char),
}

impl fmt::Debug for Key {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Enter => "Enter",
            Self::Cancel => "Cancel",
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Backspace => "Backspace",
            Self::Char(_) => "Char([redacted])",
        })
    }
}

/// A submitted, declined, or cancelled interaction.
#[derive(Eq, PartialEq)]
pub enum PromptAnswer {
    /// The user confirmed.
    Confirmed,
    /// The user explicitly declined.
    Declined,
    /// The user cancelled, or interactive input is unavailable.
    Cancelled,
    /// Submitted unmasked text.
    Text(String),
    /// Submitted masked text, cleared on drop unless ownership is transferred.
    Masked(MaskedInput),
    /// Submitted choice index.
    Choice(usize),
    /// Submitted choice indices, in option order.
    Choices(Vec<usize>),
}

/// A bounded masked terminal input allocation.
#[derive(Default, Eq, PartialEq)]
pub struct MaskedInput {
    bytes: Zeroizing<Vec<u8>>,
    used: usize,
}

impl MaskedInput {
    fn new() -> Self {
        Self {
            bytes: Zeroizing::new(vec![0; MAX_TEXT_BYTES]),
            used: 0,
        }
    }

    /// Transfers the allocation to the consumer's secret-value owner.
    ///
    /// # Errors
    /// Returns a content-free error if the validated input cannot be decoded.
    pub fn into_string(mut self) -> io::Result<String> {
        self.bytes.truncate(self.used);
        String::from_utf8(std::mem::take(&mut *self.bytes)).map_err(|error| {
            error.into_bytes().zeroize();
            io::ErrorKind::InvalidData.into()
        })
    }

    fn as_str(&self) -> &str {
        // The initialized prefix is extended only by encode_utf8.
        self.bytes
            .get(..self.used)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .unwrap_or_default()
    }

    #[implements("FR-082-AC-5")]
    fn erase_from(&mut self, start: usize) {
        if let Some(deleted) = self.bytes.get_mut(start..self.used) {
            deleted.zeroize();
            self.used = start;
        }
    }

    fn push(&mut self, value: char) {
        let end = self.used + value.len_utf8();
        if let Some(bytes) = self.bytes.get_mut(self.used..end) {
            value.encode_utf8(bytes);
            self.used = end;
        }
    }
}

enum TextInput {
    Plain(String),
    Masked(MaskedInput),
}

impl TextInput {
    fn as_str(&self) -> &str {
        match self {
            Self::Plain(text) => text,
            Self::Masked(text) => text.as_str(),
        }
    }

    fn answer(&mut self) -> PromptAnswer {
        match self {
            Self::Plain(text) => PromptAnswer::Text(std::mem::take(text)),
            Self::Masked(text) => PromptAnswer::Masked(std::mem::take(text)),
        }
    }

    fn erase_from(&mut self, start: usize) {
        match self {
            Self::Plain(text) => text.truncate(start),
            Self::Masked(text) => text.erase_from(start),
        }
    }

    fn push(&mut self, value: char) {
        match self {
            Self::Plain(text) => text.push(value),
            Self::Masked(text) => text.push(value),
        }
    }
}

struct PromptState {
    text: TextInput,
    focused: usize,
    selected: Vec<bool>,
    error: Option<&'static str>,
}

impl Renderer {
    /// Run a prompt with normalized keys and a caller-owned writer.
    ///
    /// Nonterminal input, or a surface that cannot ask this prompt, returns
    /// Cancelled without reading a key. A terminal next to a machine result asks
    /// a confirmation in plain text and no other prompt. The caller remains
    /// responsible for mutation policy.
    ///
    /// # Errors
    ///
    /// Returns an error from the writer or supplied key reader.
    #[implements("FR-048-AC-8")]
    #[implements("FR-048-AC-10", "FR-048-AC-13", "FR-082-AC-5")]
    pub fn prompt(
        self,
        writer: &mut impl Write,
        input_terminal: bool,
        prompt: Prompt<'_>,
        mut key: impl FnMut() -> io::Result<Key>,
    ) -> io::Result<PromptAnswer> {
        if !input_terminal || !self.capabilities.asks(prompt.kind) {
            return Ok(PromptAnswer::Cancelled);
        }

        let mut state = PromptState::new(prompt.kind);
        if !self.capabilities.interactive() {
            write_plain(writer, &self.prompt_view(prompt, &state, None))?;
            loop {
                if let Some(answer) = state.press(prompt.kind, key()?) {
                    write_plain(writer, &format!(" › {}", frozen(prompt.kind, &answer)))?;
                    return Ok(answer);
                }
            }
        }
        let mut view = LiveFrame::new(writer, self.capabilities);
        loop {
            view.draw(&self.prompt_view(prompt, &state, None))?;
            if let Some(answer) = state.press(prompt.kind, key()?) {
                view.draw(&self.prompt_view(prompt, &state, Some(&answer)))?;
                view.finish()?;
                return Ok(answer);
            }
        }
    }

    /// Run a prompt using the process terminal and restore its input mode.
    ///
    /// Pass whether stdin is a terminal and the diagnostic writer. Prompt
    /// input is read in raw mode, including for passwords.
    ///
    /// # Errors
    ///
    /// Returns an error from terminal mode changes, input, or output.
    #[implements("FR-048-AC-8")]
    #[implements("FR-048-AC-10")]
    #[implements("FR-048-AC-11")]
    pub fn terminal_prompt(
        self,
        writer: &mut impl Write,
        input_terminal: bool,
        prompt: Prompt<'_>,
    ) -> io::Result<PromptAnswer> {
        self.terminal_prompt_with_cancellation(writer, input_terminal, prompt, None)
    }

    pub(crate) fn terminal_prompt_with_cancellation(
        self,
        writer: &mut impl Write,
        input_terminal: bool,
        prompt: Prompt<'_>,
        mut cancelled: Option<&mut dyn FnMut() -> bool>,
    ) -> io::Result<PromptAnswer> {
        if !input_terminal || !self.capabilities.asks(prompt.kind) {
            return Ok(PromptAnswer::Cancelled);
        }
        let mut mode = RawMode::enter()?;
        let answer = self.prompt(writer, input_terminal, prompt, || {
            terminal_key(&mut cancelled)
        });
        let restored = mode.restore();
        if !io::stdin().is_terminal() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        answer.and_then(|answer| restored.map(|()| answer))
    }

    fn prompt_view(
        self,
        prompt: Prompt<'_>,
        state: &PromptState,
        answer: Option<&PromptAnswer>,
    ) -> String {
        let mut out = String::new();
        let message = safe(prompt.message);
        let question = format!("{} ", self.paint(Style::Accent, "?"));
        if let Some(answer) = answer {
            let value = frozen(prompt.kind, answer);
            hanging(
                &mut out,
                self.width(),
                &question,
                2,
                &format!("{message} {value}"),
                str::to_owned,
            );
            return out;
        }
        hanging(
            &mut out,
            self.width(),
            &question,
            2,
            &message,
            str::to_owned,
        );
        let input = format!(" {} ", self.paint(Style::Accent, "›"));
        match prompt.kind {
            PromptKind::Confirm(default) => {
                let indicator = if default { "(Y/n)" } else { "(y/N)" };
                hanging(&mut out, self.width(), &input, 3, indicator, str::to_owned);
            }
            PromptKind::Text { masked } => {
                let entered = if masked {
                    "•".repeat(state.text.as_str().graphemes(true).count())
                } else {
                    safe(state.text.as_str()).into_owned()
                };
                hanging(&mut out, self.width(), &input, 3, &entered, str::to_owned);
            }
            PromptKind::Select { choices, .. } => self.choice_rows(&mut out, choices, state, false),
            PromptKind::MultiSelect { choices, .. } => {
                self.choice_rows(&mut out, choices, state, true);
            }
        }
        if let Some(hint) = prompt.hint {
            hanging(&mut out, self.width(), "  ", 2, &safe(hint), |text| {
                self.paint(Style::Dim, text)
            });
        }
        if let Some(error) = state.error {
            hanging(&mut out, self.width(), "  ", 2, error, |text| {
                self.paint(Style::Error, text)
            });
        }
        out
    }

    fn choice_rows(
        self,
        out: &mut String,
        choices: &[Choice<'_>],
        state: &PromptState,
        multiple: bool,
    ) {
        for (index, choice) in choices.iter().enumerate() {
            let focus = if state.focused == index {
                format!("{} ", self.paint(Style::Accent, "›"))
            } else {
                "  ".to_owned()
            };
            let checkbox = if multiple {
                if state.selected.get(index).copied() == Some(true) {
                    "[•] "
                } else {
                    "[ ] "
                }
            } else {
                ""
            };
            let prefix = format!("{focus}{checkbox}");
            let label = safe(choice.label);
            let label = choice.hint.map_or_else(
                || label.to_string(),
                |hint| format!("{label}  {}", safe(hint)),
            );
            hanging(
                out,
                self.width(),
                &prefix,
                if multiple { 6 } else { 2 },
                &label,
                str::to_owned,
            );
        }
    }
}

impl PromptState {
    fn new(kind: PromptKind<'_>) -> Self {
        let (focused, selected) = match kind {
            PromptKind::Select { choices, default } => (
                default.filter(|index| *index < choices.len()).unwrap_or(0),
                Vec::new(),
            ),
            PromptKind::MultiSelect {
                choices, defaults, ..
            } => (
                0,
                (0..choices.len())
                    .map(|index| defaults.contains(&index))
                    .collect(),
            ),
            PromptKind::Confirm(_) | PromptKind::Text { .. } => (0, Vec::new()),
        };
        Self {
            focused,
            selected,
            text: if matches!(kind, PromptKind::Text { masked: true }) {
                TextInput::Masked(MaskedInput::new())
            } else {
                TextInput::Plain(String::new())
            },
            error: None,
        }
    }

    fn press(&mut self, kind: PromptKind<'_>, key: Key) -> Option<PromptAnswer> {
        if key == Key::Cancel {
            return Some(PromptAnswer::Cancelled);
        }
        match kind {
            PromptKind::Confirm(default) => confirm_key(default, key),
            PromptKind::Text { .. } => self.text_key(key),
            PromptKind::Select { choices, .. } => {
                if key == Key::Enter {
                    return Some(
                        choices
                            .get(self.focused)
                            .map_or(PromptAnswer::Cancelled, |_| {
                                PromptAnswer::Choice(self.focused)
                            }),
                    );
                }
                self.move_choice(choices.len(), key);
                None
            }
            PromptKind::MultiSelect {
                choices, required, ..
            } => self.multi_key(choices.len(), required, key),
        }
    }

    fn text_key(&mut self, key: Key) -> Option<PromptAnswer> {
        match key {
            Key::Enter if self.error.is_none() => Some(self.text.answer()),
            Key::Backspace => {
                if let Some((start, _)) = self.text.as_str().grapheme_indices(true).next_back() {
                    self.text.erase_from(start);
                    self.error = None;
                }
                None
            }
            Key::Char(ch) if !ch.is_control() => {
                if self.text.as_str().len() + ch.len_utf8() <= MAX_TEXT_BYTES {
                    self.text.push(ch);
                } else {
                    self.error = Some("Input is too long.");
                }
                None
            }
            Key::Enter | Key::Char(_) | Key::Up | Key::Down | Key::Cancel => None,
        }
    }

    fn multi_key(&mut self, options: usize, required: bool, key: Key) -> Option<PromptAnswer> {
        match key {
            Key::Enter => {
                let selected: Vec<_> = self
                    .selected
                    .iter()
                    .enumerate()
                    .filter_map(|(index, selected)| selected.then_some(index))
                    .collect();
                if selected.is_empty() && required {
                    if options == 0 {
                        return Some(PromptAnswer::Cancelled);
                    }
                    self.error = Some("Select at least one option.");
                    None
                } else {
                    Some(PromptAnswer::Choices(selected))
                }
            }
            Key::Char(' ') => {
                if let Some(selected) = self.selected.get_mut(self.focused) {
                    *selected = !*selected;
                    self.error = None;
                }
                None
            }
            Key::Up | Key::Down => {
                self.move_choice(options, key);
                None
            }
            Key::Backspace | Key::Char(_) | Key::Cancel => None,
        }
    }

    fn move_choice(&mut self, len: usize, key: Key) {
        if len == 0 {
            return;
        }
        match key {
            Key::Up => self.focused = self.focused.checked_sub(1).unwrap_or(len - 1),
            Key::Down => self.focused = (self.focused + 1) % len,
            Key::Enter | Key::Cancel | Key::Backspace | Key::Char(_) => {}
        }
    }
}

fn confirm_key(default: bool, key: Key) -> Option<PromptAnswer> {
    let answer = match key {
        Key::Char('y' | 'Y') => true,
        Key::Char('n' | 'N') => false,
        Key::Enter => default,
        Key::Up | Key::Down | Key::Backspace | Key::Char(_) | Key::Cancel => return None,
    };
    Some(if answer {
        PromptAnswer::Confirmed
    } else {
        PromptAnswer::Declined
    })
}

/// Write lines to a terminal in raw mode, which needs an explicit carriage return.
fn write_plain(writer: &mut impl Write, text: &str) -> io::Result<()> {
    for line in text.lines() {
        write!(writer, "{line}\r\n")?;
    }
    writer.flush()
}

fn frozen(kind: PromptKind<'_>, answer: &PromptAnswer) -> String {
    match (kind, answer) {
        (_, PromptAnswer::Confirmed) => "Yes".to_owned(),
        (_, PromptAnswer::Declined) => "No".to_owned(),
        (_, PromptAnswer::Cancelled) => "«cancelled»".to_owned(),
        (_, PromptAnswer::Masked(_)) => "••••••••".to_owned(),
        (_, PromptAnswer::Text(text)) if text.is_empty() => "«empty»".to_owned(),
        (_, PromptAnswer::Text(text)) => safe(text).into_owned(),
        (PromptKind::Select { choices, .. }, PromptAnswer::Choice(index)) => choices
            .get(*index)
            .map_or(String::new(), |choice| safe(choice.label).into_owned()),
        (PromptKind::MultiSelect { choices, .. }, PromptAnswer::Choices(indices)) => {
            if indices.is_empty() {
                "«none»".to_owned()
            } else {
                indices
                    .iter()
                    .filter_map(|index| choices.get(*index))
                    .map(|choice| safe(choice.label))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        _ => String::new(),
    }
}

#[implements("FR-082-AC-2")]
fn terminal_key(cancelled: &mut Option<&mut dyn FnMut() -> bool>) -> io::Result<Key> {
    loop {
        if cancelled.as_mut().is_some_and(|check| check()) {
            return Ok(Key::Cancel);
        }
        if !io::stdin().is_terminal() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if !poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(event) = read()? else {
            continue;
        };
        if event.kind == KeyEventKind::Release {
            continue;
        }
        let key = match event.code {
            KeyCode::Esc => Key::Cancel,
            KeyCode::Char('c' | 'd') if event.modifiers.contains(KeyModifiers::CONTROL) => {
                Key::Cancel
            }
            KeyCode::Enter => Key::Enter,
            KeyCode::Up => Key::Up,
            KeyCode::Down => Key::Down,
            KeyCode::Backspace => Key::Backspace,
            KeyCode::Char(ch) if !event.modifiers.contains(KeyModifiers::CONTROL) => Key::Char(ch),
            _ => continue,
        };
        return Ok(key);
    }
}
