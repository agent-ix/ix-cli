// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Remove secrets from saved diagnostics (FR-185).

use std::ops::Range;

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

/// A shorter value is masked only where it is a word of its own.
const WHOLE_WORD_BELOW: usize = 4;

/// The values to remove from every saved text, grouped by their first byte.
pub(super) struct Redactor(Vec<Vec<Vec<u8>>>);

impl Redactor {
    /// Take every value of `kubectl get secrets -A -o json`, encoded and decoded.
    pub(super) fn from_secrets(listing: &[u8]) -> Option<Self> {
        let listing: serde_json::Value = serde_json::from_slice(listing).ok()?;
        let mut values = vec![Vec::new(); 256];
        let mut add = |value: &str| {
            let bytes = value.as_bytes();
            if let Some(group) = bytes
                .first()
                .and_then(|first| values.get_mut(usize::from(*first)))
            {
                group.push(bytes.to_vec());
            }
        };
        for item in listing.get("items")?.as_array()? {
            let Some(data) = item.get("data").and_then(serde_json::Value::as_object) else {
                continue;
            };
            for encoded in data.values().filter_map(serde_json::Value::as_str) {
                add(encoded);
                let Some(text) = STANDARD
                    .decode(encoded)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                else {
                    continue;
                };
                add(text.trim());
                // A short line of a longer value, such as a brace, is no secret.
                text.lines()
                    .map(str::trim)
                    .filter(|line| line.len() >= WHOLE_WORD_BELOW)
                    .for_each(&mut add);
            }
        }
        Some(Self(values))
    }

    /// Mask known values and the rest of any line that assigns a credential.
    #[implements("FR-185-AC-5")]
    pub(super) fn clean(&self, text: &str) -> String {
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
        let word = |at: usize| {
            text.bytes
                .get(at)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        };
        for (start, first) in text.bytes.iter().enumerate() {
            let Some(group) = self.0.get(usize::from(*first)) else {
                continue;
            };
            for value in group {
                let end = start + value.len();
                if text.bytes.get(start..end) != Some(value.as_slice())
                    || (value.len() < WHOLE_WORD_BELOW
                        && (start.checked_sub(1).is_some_and(word) || word(end)))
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
