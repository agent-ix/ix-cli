// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Remove secrets from diagnostics (FR-185, FR-065).

use std::ops::Range;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_trace_rs::implements;
use serde::Deserialize as _;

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

/// A shorter value is masked only where it is a word of its own.
const WHOLE_WORD_BELOW: usize = 4;

/// Longest provider text in one diagnostic, in characters.
const MAX_DIAGNOSTIC: usize = 2048;

struct Value {
    bytes: Vec<u8>,
    short: bool,
}

/// The values to remove from a text, grouped by their first byte.
pub struct Redactor(Vec<Vec<Value>>);

impl Redactor {
    /// Take every value of `kubectl get secrets -A -o json`, encoded and decoded.
    ///
    /// Returns nothing for a text that is not such a listing.
    #[must_use]
    pub fn from_secrets(listing: &[u8]) -> Option<Self> {
        let listing: serde_json::Value = serde_json::from_slice(listing).ok()?;
        let mut known = Self::empty();
        for item in listing.get("items")?.as_array()? {
            known.add_secret(item);
        }
        Some(known)
    }

    /// Take the Secret values of a submitted manifest and the credentials of a kubeconfig user.
    ///
    /// Returns nothing if the manifest cannot be read, because its values are then unknown.
    pub(crate) fn from_request(manifest: &[u8], user: &serde_json::Value) -> Option<Self> {
        let mut known = Self::empty();
        if !manifest.is_empty() {
            for document in yaml_serde::Deserializer::from_slice(manifest) {
                if let Some(object) = Option::<serde_json::Value>::deserialize(document).ok()? {
                    known.add_manifest(&object);
                }
            }
        }
        for name in ["token", "password"] {
            if let Some(credential) = user.get(name).and_then(serde_json::Value::as_str) {
                known.add_text(credential);
            }
        }
        if let Some(key) = user
            .get("client-key-data")
            .and_then(serde_json::Value::as_str)
        {
            known.add_encoded(key);
        }
        Some(known)
    }

    fn empty() -> Self {
        Self(std::iter::repeat_with(Vec::new).take(256).collect())
    }

    fn add_manifest(&mut self, object: &serde_json::Value) {
        if object.get("kind").and_then(serde_json::Value::as_str) == Some("Secret") {
            self.add_secret(object);
        }
        let items = object.get("items").and_then(serde_json::Value::as_array);
        for item in items.into_iter().flatten() {
            self.add_manifest(item);
        }
    }

    fn add_secret(&mut self, secret: &serde_json::Value) {
        let values = |member: &str| {
            let map = secret.get(member).and_then(serde_json::Value::as_object);
            map.into_iter()
                .flat_map(serde_json::Map::values)
                .filter_map(serde_json::Value::as_str)
        };
        values("data").for_each(|encoded| self.add_encoded(encoded));
        for text in values("stringData") {
            // The API server returns this value encoded.
            self.add(&STANDARD.encode(text));
            self.add_text(text);
        }
    }

    fn add_encoded(&mut self, encoded: &str) {
        self.add(encoded);
        let decoded = STANDARD.decode(encoded).ok();
        if let Some(text) = decoded.and_then(|bytes| String::from_utf8(bytes).ok()) {
            self.add_text(&text);
        }
    }

    fn add_text(&mut self, text: &str) {
        self.add(text.trim());
        // A short line of a longer value, such as a brace, is no secret.
        text.lines()
            .map(str::trim)
            .filter(|line| line.len() >= WHOLE_WORD_BELOW)
            .for_each(|line| self.add(line));
    }

    fn add(&mut self, value: &str) {
        let bytes = value.as_bytes();
        if let Some(group) = bytes
            .first()
            .and_then(|first| self.0.get_mut(usize::from(*first)))
        {
            group.push(Value {
                bytes: bytes.to_vec(),
                short: value.chars().count() < WHOLE_WORD_BELOW,
            });
        }
    }

    /// Put the error text of `kubectl` on one line without secrets.
    #[implements("FR-065-AC-6")]
    pub(crate) fn diagnostic(&self, text: &str) -> String {
        let line = self
            .clean(text)
            .lines()
            .map(|line| {
                let start = line.trim_start();
                if start.starts_with('{') || start.starts_with("Object:") {
                    MASK.to_owned()
                } else {
                    mask_urls(line)
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let line = line
            .split(|character: char| character.is_whitespace() || character.is_control())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let excess = line.chars().count().saturating_sub(MAX_DIAGNOSTIC);
        if excess == 0 {
            line
        } else {
            let end: String = line.chars().skip(excess).collect();
            format!("...{end}")
        }
    }

    /// Mask known values and the rest of any line that assigns a credential.
    #[implements("FR-185-AC-5")]
    #[must_use]
    pub fn clean(&self, text: &str) -> String {
        let mut found = Vec::new();
        self.find(&Decoded::verbatim(text), &mut found);
        if text.contains('\\') {
            self.find(&Decoded::json(text), &mut found);
        }
        if text.contains('%') {
            self.find(&Decoded::percent(text, false), &mut found);
        }
        // A form writes a space as `+`.
        if text.contains('+') {
            self.find(&Decoded::percent(text, true), &mut found);
        }
        mask(text, found)
            .lines()
            .map(|line| mask_assignment(line) + "\n")
            .collect()
    }

    /// Add the source range of every value that the decoded text holds.
    fn find(&self, text: &Decoded, found: &mut Vec<Range<usize>>) {
        for (start, first) in text.bytes.iter().enumerate() {
            let Some(group) = self.0.get(usize::from(*first)) else {
                continue;
            };
            for value in group {
                let end = start + value.bytes.len();
                if text.bytes.get(start..end) != Some(value.bytes.as_slice())
                    || (value.short
                        && (text.letter_or_digit_before(start) || text.letter_or_digit_after(end)))
                {
                    continue;
                }
                if let (Some(from), Some(to)) = (text.spans.get(start), text.spans.get(end - 1)) {
                    found.push(from.start..to.end);
                }
            }
        }
    }
}

/// A text with one kind of escape resolved, and where each byte of it came from.
struct Decoded {
    bytes: Vec<u8>,
    spans: Vec<Range<usize>>,
}

impl Decoded {
    fn letter_or_digit_before(&self, at: usize) -> bool {
        let begin = at.saturating_sub(4);
        (begin..at)
            .rev()
            .find_map(|start| {
                std::str::from_utf8(self.bytes.get(start..at)?)
                    .ok()
                    .and_then(|text| text.chars().next_back())
            })
            .is_some_and(char::is_alphanumeric)
    }

    fn letter_or_digit_after(&self, at: usize) -> bool {
        let end = self.bytes.len().min(at.saturating_add(4));
        (at.saturating_add(1)..=end)
            .find_map(|end| {
                std::str::from_utf8(self.bytes.get(at..end)?)
                    .ok()
                    .and_then(|text| text.chars().next())
            })
            .is_some_and(char::is_alphanumeric)
    }

    /// Resolve `text` with `next`, which reads one unit from a tail and returns its bytes
    /// with the number of bytes that it read.
    fn with(text: &str, next: impl Fn(&[u8]) -> Option<(Vec<u8>, usize)>) -> Self {
        let mut decoded = Self {
            bytes: Vec::with_capacity(text.len()),
            spans: Vec::with_capacity(text.len()),
        };
        let source = text.as_bytes();
        let mut at = 0;
        while let Some(tail @ [first, ..]) = source.get(at..) {
            let (bytes, read) = next(tail).unwrap_or_else(|| (vec![*first], 1));
            for byte in bytes {
                decoded.bytes.push(byte);
                decoded.spans.push(at..at + read);
            }
            at += read;
        }
        decoded
    }

    fn verbatim(text: &str) -> Self {
        Self::with(text, |_| None)
    }

    fn percent(text: &str, form: bool) -> Self {
        Self::with(text, |tail| match tail {
            [b'%', high, low, ..] => Some((vec![hex(&[*high, *low])?.try_into().ok()?], 3)),
            [b'+', ..] if form => Some((vec![b' '], 1)),
            _ => None,
        })
    }

    fn json(text: &str) -> Self {
        Self::with(text, |tail| {
            let [b'\\', kind, rest @ ..] = tail else {
                return None;
            };
            let byte = match kind {
                b'"' | b'\\' | b'/' => *kind,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'b' => 0x08,
                b'f' => 0x0c,
                b'u' => {
                    let (character, read) = unicode(rest)?;
                    return Some((character.to_string().into_bytes(), 2 + read));
                }
                _ => return None,
            };
            Some((vec![byte], 2))
        })
    }
}

fn hex(digits: &[u8]) -> Option<u32> {
    digits.iter().try_fold(0, |value, digit| {
        Some(value * 16 + char::from(*digit).to_digit(16)?)
    })
}

/// The character of the digits after `\u`, which takes a second escape for a surrogate pair.
fn unicode(tail: &[u8]) -> Option<(char, usize)> {
    let first = hex(tail.get(..4)?)?;
    if let Some(character) = char::from_u32(first) {
        return Some((character, 4));
    }
    let [b'\\', b'u', digits @ ..] = tail.get(4..10)? else {
        return None;
    };
    let pair = [
        u16::try_from(first).ok()?,
        u16::try_from(hex(digits)?).ok()?,
    ];
    Some((char::decode_utf16(pair).next()?.ok()?, 10))
}

/// Replace each range, and ranges that overlap, with one mark.
fn mask(text: &str, mut found: Vec<Range<usize>>) -> String {
    found.sort_by_key(|range| range.start);
    let source = text.as_bytes();
    let mut masked = Vec::with_capacity(source.len());
    let mut copied = 0;
    for range in found {
        if range.start >= copied {
            masked.extend(source.get(copied..range.start).unwrap_or_default());
            masked.extend(MASK.as_bytes());
        }
        copied = copied.max(range.end);
    }
    masked.extend(source.get(copied..).unwrap_or_default());
    String::from_utf8_lossy(&masked).into_owned()
}

/// Mask the user information and the query of every URL in a line.
fn mask_urls(line: &str) -> String {
    let mut masked = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, after)) = rest.split_once("://") {
        masked.push_str(before);
        masked.push_str("://");
        let end = after
            .find(|character: char| character.is_whitespace() || "\"'`<>".contains(character))
            .unwrap_or(after.len());
        let (url, tail) = after.split_at(end);
        let (address, query) = match url.split_once('?') {
            Some((address, _)) => (address, true),
            None => (url, false),
        };
        // An unescaped `/` in a password would end the authority early.
        match address.rsplit_once('@') {
            Some((_, host)) => {
                masked.push_str(MASK);
                masked.push('@');
                masked.push_str(host);
            }
            None => masked.push_str(address),
        }
        if query {
            masked.push('?');
            masked.push_str(MASK);
        }
        rest = tail;
    }
    masked.push_str(rest);
    masked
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
