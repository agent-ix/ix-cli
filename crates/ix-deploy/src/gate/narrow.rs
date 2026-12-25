// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Limit a namespace list or watch to the objects of the release.

use std::collections::BTreeSet;
use std::io::{self, BufRead as _, BufReader, Read};

use ix_trace_rs::implements;
use serde_json::Value;

/// Upper bound of one watch event, above the size limit of any stored object.
const MAX_EVENT: u64 = 8 * 1024 * 1024;

fn name(object: &Value) -> Option<&str> {
    object.pointer("/metadata/name")?.as_str()
}

/// Keep only the named items of a list.
#[implements("FR-160-AC-8")]
pub(super) fn list(bytes: &[u8], names: &BTreeSet<String>) -> Option<Vec<u8>> {
    let mut list: Value = serde_json::from_slice(bytes).ok()?;
    list.get_mut("items")?
        .as_array_mut()?
        .retain(|item| name(item).is_some_and(|name| names.contains(name)));
    Some(list.to_string().into_bytes())
}

/// Watch stream that yields only events about the named objects.
pub(super) struct Events {
    source: BufReader<Box<dyn Read + Send>>,
    names: BTreeSet<String>,
    line: io::Cursor<Vec<u8>>,
}

impl Events {
    pub(super) fn new(source: Box<dyn Read + Send>, names: BTreeSet<String>) -> Self {
        Self {
            source: BufReader::new(source),
            names,
            line: io::Cursor::default(),
        }
    }

    fn admits(&self, line: &[u8]) -> bool {
        serde_json::from_slice::<Value>(line).is_ok_and(|event| {
            match event.get("type").and_then(Value::as_str) {
                // These carry a version or a status and no object of the namespace.
                Some("BOOKMARK" | "ERROR") => true,
                _ => event
                    .get("object")
                    .and_then(name)
                    .is_some_and(|name| self.names.contains(name)),
            }
        })
    }
}

impl Read for Events {
    #[implements("FR-160-AC-8")]
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let count = self.line.read(buffer)?;
            if count > 0 || buffer.is_empty() {
                return Ok(count);
            }
            let mut line = Vec::new();
            self.source
                .by_ref()
                .take(MAX_EVENT)
                .read_until(b'\n', &mut line)?;
            if line.is_empty() {
                return Ok(0);
            }
            if self.admits(&line) {
                self.line = io::Cursor::new(line);
            }
        }
    }
}
