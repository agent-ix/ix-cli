// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::io::{self, Write};

use ix_trace_rs::trace;

use crate::{Capabilities, Key, Prompt, PromptAnswer, PromptKind, Renderer, Theme};

use super::{PromptState, TextInput};

const MASKED: Prompt<'_> = Prompt {
    message: "Credential",
    hint: None,
    kind: PromptKind::Text { masked: true },
};

#[test]
#[trace("FR-082-AC-5")]
fn backspace_clears_every_byte_of_a_masked_grapheme() -> io::Result<()> {
    let mut state = PromptState::new(MASKED.kind);
    let retained = "az";
    let removed = "👨‍👩‍👧";
    for key in retained.chars().chain(removed.chars()).map(Key::Char) {
        assert!(state.press(MASKED.kind, key).is_none());
    }
    assert!(state.press(MASKED.kind, Key::Backspace).is_none());
    let TextInput::Masked(value) = &state.text else {
        return Err(io::Error::other("masked prompt used an unprotected buffer"));
    };
    assert_eq!(value.as_str(), retained);
    let deleted = value
        .bytes
        .get(retained.len()..retained.len() + removed.len());
    assert_eq!(deleted, Some(vec![0; removed.len()].as_slice()));
    assert_eq!(format!("{:?}", Key::Char('ñ')), "Char([redacted])");
    Ok(())
}

#[test]
#[trace("FR-082-AC-5")]
fn cancellation_and_io_failure_release_protected_input() {
    let renderer = Renderer::new(Capabilities::new(80, true, true, false), Theme::Auto, None);
    let sentinel = "s3ñ";
    let keys = || sentinel.chars().map(Key::Char).map(Ok);

    let mut cancelled = keys().chain([Ok(Key::Cancel)]);
    let mut transcript = Vec::new();
    let result = renderer.prompt(&mut transcript, true, MASKED, || {
        cancelled
            .next()
            .unwrap_or_else(|| Err(io::ErrorKind::UnexpectedEof.into()))
    });
    assert!(matches!(result, Ok(PromptAnswer::Cancelled)));
    assert!(!String::from_utf8_lossy(&transcript).contains(sentinel));

    let mut disconnected = keys();
    let mut transcript = Vec::new();
    let result = renderer.prompt(&mut transcript, true, MASKED, || {
        disconnected
            .next()
            .unwrap_or_else(|| Err(io::ErrorKind::UnexpectedEof.into()))
    });
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
    assert!(!String::from_utf8_lossy(&transcript).contains(sentinel));

    let mut submitted = keys().chain([Ok(Key::Enter)]);
    let mut drawn = FailOnSubmission(Vec::new());
    let result = renderer.prompt(&mut drawn, true, MASKED, || {
        submitted
            .next()
            .unwrap_or_else(|| Err(io::ErrorKind::UnexpectedEof.into()))
    });
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::BrokenPipe));
    assert!(!String::from_utf8_lossy(&drawn.0).contains(sentinel));
}

struct FailOnSubmission(Vec<u8>);

impl Write for FailOnSubmission {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if String::from_utf8_lossy(bytes).contains("••••••••") {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
