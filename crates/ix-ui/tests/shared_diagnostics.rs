// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Verify shared terminal delivery against a disposable diagnostic writer.

use std::io::{self, Write};

use ix_cli_kit::streams::DiagnosticsFormat;
use ix_trace_rs::trace;
use ix_ui::{Capabilities, Record, Renderer, TerminalSession, Theme};

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    fail_next: bool,
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if std::mem::take(&mut self.fail_next) {
            return Err(io::Error::other("fixture write failure"));
        }
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
#[trace("FR-048-AC-12")]
fn a_shared_diagnostic_can_be_retried_and_is_delivered_once() -> io::Result<()> {
    let mut output = Output {
        fail_next: true,
        ..Output::default()
    };
    let renderer = Renderer::new(
        Capabilities::new(80, false, false, false),
        Theme::Auto,
        None,
    );
    let mut session = TerminalSession::new(&mut output, renderer, DiagnosticsFormat::Json, false);
    let failure = Record::error("fixture", "The nested operation failed.");
    session.share(|outer, nested| {
        assert!(nested.final_diagnostic(failure).is_err());
        outer.final_diagnostic(failure)?;
        nested.final_diagnostic(failure)
    })?;
    session.final_diagnostic(failure)?;
    assert_eq!(String::from_utf8_lossy(&output.bytes).lines().count(), 1);
    Ok(())
}
