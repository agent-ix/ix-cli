// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Remove secrets from saved diagnostics (FR-185).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_trace_rs::implements;

const MASK: &str = "[redacted]";
const KEYWORDS: [&str; 7] = [
    "password",
    "passwd",
    "token",
    "secret",
    "authorization",
    "api_key",
    "apikey",
];

/// The values to remove from every saved text.
pub(super) struct Redactor(Vec<String>);

impl Redactor {
    /// Take every value of `kubectl get secrets -A -o json`, encoded and decoded.
    pub(super) fn from_secrets(listing: &[u8]) -> Option<Self> {
        let listing: serde_json::Value = serde_json::from_slice(listing).ok()?;
        let mut values = Vec::new();
        for item in listing.get("items")?.as_array()? {
            let Some(data) = item.get("data").and_then(serde_json::Value::as_object) else {
                continue;
            };
            for encoded in data.values().filter_map(serde_json::Value::as_str) {
                values.push(encoded.to_owned());
                if let Some(text) = STANDARD
                    .decode(encoded)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                {
                    values.extend(text.lines().map(|line| line.trim().to_owned()));
                }
            }
        }
        values.retain(|value| value.len() >= 4);
        // Longest first, so that no shorter value splits a longer one.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        Some(Self(values))
    }

    /// Mask known values and the rest of any line that assigns a credential.
    #[implements("FR-185-AC-5")]
    pub(super) fn clean(&self, text: &str) -> String {
        let known = self
            .0
            .iter()
            .fold(text.to_owned(), |text, value| text.replace(value, MASK));
        known
            .lines()
            .map(|line| mask_assignment(line) + "\n")
            .collect()
    }
}

fn mask_assignment(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let cut = KEYWORDS
        .iter()
        .filter_map(|word| {
            let after = lower.find(word)? + word.len();
            let delimiter = lower.get(after..)?.find(['=', ':'])?;
            Some(after + delimiter + 1)
        })
        .min();
    match cut.and_then(|at| line.get(..at)) {
        Some(head) => format!("{head}{MASK}"),
        None => line.to_owned(),
    }
}
