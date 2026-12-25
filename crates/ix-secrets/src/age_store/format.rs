// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Age and YAML codecs for the existing per-namespace wire format.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};

use age::secrecy::ExposeSecret;
use ix_trace_rs::implements;
use saphyr_parser::{Event, Parser, ScalarStyle};
use zeroize::Zeroizing;

use crate::address::valid_component;
use crate::{SecretsError, SecretsErrorCode};

pub(super) const MAX_IDENTITY: u64 = 4 * 1024;
pub(super) const MAX_BLOB: u64 = 16 * 1024 * 1024;

const BYTE_ORDER_MARK: [u8; 3] = [0xef, 0xbb, 0xbf];
const ESCAPED_REPLACEMENT: &[u8; 6] = b"\\uFFFD";

#[derive(Default)]
pub(super) struct Secrets(pub(super) BTreeMap<String, Zeroizing<String>>);

pub(super) fn parse_identity(bytes: &[u8]) -> Result<age::x25519::Identity, SecretsError> {
    std::str::from_utf8(bytes)
        .map_err(|_| SecretsErrorCode::IdentityInvalid)?
        .trim()
        .parse()
        .map_err(|_| SecretsErrorCode::IdentityInvalid.into())
}

pub(super) fn identity_bytes(identity: &age::x25519::Identity) -> Zeroizing<Vec<u8>> {
    let serialized = identity.to_string();
    let text = serialized.expose_secret().as_bytes();
    let mut bytes = Zeroizing::new(Vec::with_capacity(text.len() + 1));
    bytes.extend_from_slice(text);
    bytes.push(b'\n');
    bytes
}

/// Reads to the end within one allocation, which is cleared on release.
///
/// Growing a buffer would free earlier copies of its contents without clearing them.
/// Returns `None` if the reader still had data when `capacity` bytes were filled.
pub(super) fn read_fixed(
    mut reader: impl Read,
    capacity: usize,
) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    let mut bytes = Zeroizing::new(vec![0; capacity]);
    let mut filled = 0;
    while let Some(free) = bytes.get_mut(filled..).filter(|free| !free.is_empty()) {
        match reader.read(free) {
            Ok(0) => {
                bytes.truncate(filled);
                return Ok(Some(bytes));
            }
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

pub(super) fn decrypt(
    binary: &[u8],
    identity: &age::x25519::Identity,
) -> Result<Secrets, SecretsError> {
    check_limit(binary.len())?;
    let failure = |_| SecretsErrorCode::CiphertextInvalid;
    let decryptor = age::Decryptor::new(binary).map_err(failure)?;
    let reader = decryptor
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(failure)?;
    // The age header and authentication tags make plaintext shorter than its ciphertext.
    let plaintext = read_fixed(reader, binary.len())
        .ok()
        .flatten()
        .ok_or(SecretsErrorCode::CiphertextInvalid)?;
    decode(plaintext)
}

pub(super) fn encrypt(
    secrets: &Secrets,
    identity: &age::x25519::Identity,
) -> Result<Vec<u8>, SecretsError> {
    let plain = encode(secrets)?;
    let recipient = identity.to_public();
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    let mut ciphertext = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut ciphertext)
        .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    writer
        .write_all(&plain)
        .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    writer
        .finish()
        .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    check_limit(ciphertext.len())?;
    Ok(ciphertext)
}

fn check_limit(size: usize) -> Result<(), SecretsError> {
    if u64::try_from(size).map_or(true, |size| size > MAX_BLOB) {
        return Err(SecretsErrorCode::AgeLimit.into());
    }
    Ok(())
}

/// Encodes entries as YAML double-quoted scalars, for which JSON strings are valid.
fn encode(secrets: &Secrets) -> Result<Zeroizing<Vec<u8>>, SecretsError> {
    let mut size = Size(0);
    write_entries(&mut size, secrets).map_err(|_| SecretsErrorCode::AgeLimit)?;
    check_limit(size.0)?;
    let mut plain = Zeroizing::new(Vec::with_capacity(size.0));
    write_entries(&mut *plain, secrets).map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    Ok(plain)
}

fn write_entries(writer: &mut impl Write, secrets: &Secrets) -> io::Result<()> {
    for (name, value) in &secrets.0 {
        serde_json::to_writer(&mut *writer, name)?;
        writer.write_all(b": ")?;
        serde_json::to_writer(&mut *writer, value.as_str())?;
        writer.write_all(b"\n")?;
    }
    Ok(())
}

/// Measures the encoded text so that the encoder can allocate once.
struct Size(usize);

impl Write for Size {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Malformed {
    /// The scanner stopped at this character index.
    Scan(usize),
    /// The document is valid YAML of an unsupported shape.
    Shape,
}

#[implements("FR-080-AC-2", "FR-080-AC-14")]
fn decode(mut plaintext: Zeroizing<Vec<u8>>) -> Result<Secrets, SecretsError> {
    // UTF-8 decoding drops one byte order mark at the start of the text.
    let start = if plaintext.starts_with(&BYTE_ORDER_MARK) {
        BYTE_ORDER_MARK.len()
    } else {
        0
    };
    let text = plaintext.get_mut(start..).unwrap_or_default();
    if text.is_empty() {
        return Ok(Secrets::default());
    }
    if !contains(text, BYTE_ORDER_MARK) {
        return decode_entries(text);
    }
    // The YAML scanner refuses a mark inside a document, where npm writes it unquoted.
    let stand_in = unused_character(text).ok_or(SecretsErrorCode::CiphertextInvalid)?;
    replace_all(text, BYTE_ORDER_MARK, stand_in);
    let mut secrets = decode_entries(text)?;
    for value in secrets.0.values_mut() {
        let mut bytes = Zeroizing::new(std::mem::take(&mut **value).into_bytes());
        replace_all(&mut bytes, stand_in, BYTE_ORDER_MARK);
        **value = String::from_utf8(std::mem::take(&mut *bytes))
            .map_err(|_| SecretsErrorCode::CiphertextInvalid)?;
    }
    Ok(secrets)
}

fn contains(text: &[u8], character: [u8; 3]) -> bool {
    text.windows(3).any(|bytes| bytes == character)
}

/// Finds a private-use character that the text neither contains nor escapes.
///
/// Every candidate has the length of a byte order mark, so it can replace one in place.
fn unused_character(text: &[u8]) -> Option<[u8; 3]> {
    ('\u{e000}'..='\u{f8ff}').find_map(|candidate| {
        let mut encoded = [0; 3];
        candidate.encode_utf8(&mut encoded);
        let escape = format!("{:04x}", u32::from(candidate));
        let escaped = text
            .windows(escape.len())
            .any(|bytes| bytes.eq_ignore_ascii_case(escape.as_bytes()));
        (!escaped && !contains(text, encoded)).then_some(encoded)
    })
}

fn replace_all(mut text: &mut [u8], from: [u8; 3], to: [u8; 3]) {
    while let Some(index) = text.windows(3).position(|bytes| bytes == from) {
        let (found, rest) = text
            .get_mut(index..)
            .unwrap_or_default()
            .split_at_mut_checked(3)
            .unwrap_or_default();
        found.copy_from_slice(&to);
        text = rest;
    }
}

fn decode_entries(plaintext: &mut [u8]) -> Result<Secrets, SecretsError> {
    loop {
        let text =
            std::str::from_utf8(plaintext).map_err(|_| SecretsErrorCode::CiphertextInvalid)?;
        let stopped = match parse(text) {
            Ok(secrets) => return Ok(secrets),
            Err(Malformed::Shape) => return Err(SecretsErrorCode::CiphertextInvalid.into()),
            Err(Malformed::Scan(index)) => text.char_indices().nth(index).map(|(byte, _)| byte),
        };
        // Each pass repairs one whole scalar, so the loop ends after the last entry.
        let repaired = stopped
            .and_then(|start| plaintext.get_mut(start..))
            .is_some_and(replace_lone_surrogates);
        if !repaired {
            return Err(SecretsErrorCode::CiphertextInvalid.into());
        }
    }
}

fn parse(text: &str) -> Result<Secrets, Malformed> {
    let mut parser = Parser::new_from_str(text);
    let mut next = || match parser.next() {
        Some(Ok((event, _))) => Ok(event),
        Some(Err(error)) => Err(Malformed::Scan(error.marker().index())),
        None => Err(Malformed::Shape),
    };
    let (Event::StreamStart, Event::DocumentStart(_), Event::MappingStart(_, None)) =
        (next()?, next()?, next()?)
    else {
        return Err(Malformed::Shape);
    };
    let mut secrets = Secrets::default();
    loop {
        let name = match next()? {
            Event::MappingEnd => break,
            Event::Scalar(name, _, _, None) => name,
            _ => return Err(Malformed::Shape),
        };
        let value = string(next()?).ok_or(Malformed::Shape)?;
        if !valid_component(&name) || secrets.0.contains_key(&*name) {
            return Err(Malformed::Shape);
        }
        secrets.0.insert(name.into_owned(), value);
    }
    match (next()?, next()?) {
        (Event::DocumentEnd, Event::StreamEnd) => Ok(secrets),
        _ => Err(Malformed::Shape),
    }
}

fn string(event: Event<'_>) -> Option<Zeroizing<String>> {
    let Event::Scalar(text, style, _, tag) = event else {
        return None;
    };
    let text = Zeroizing::new(Cow::into_owned(text));
    let is_string = match tag {
        None => style != ScalarStyle::Plain || is_core_string(&text),
        Some(tag) => tag.is_yaml_core_schema() && tag.suffix == "str",
    };
    is_string.then_some(text)
}

/// Resolves an untagged plain scalar by the YAML 1.2 core schema.
fn is_core_string(text: &str) -> bool {
    if matches!(
        text,
        "" | "~"
            | "null"
            | "Null"
            | "NULL"
            | "true"
            | "True"
            | "TRUE"
            | "false"
            | "False"
            | "FALSE"
            | ".nan"
            | ".NaN"
            | ".NAN"
    ) {
        return false;
    }
    if let Some(digits) = text.strip_prefix("0o") {
        return digits.is_empty() || !digits.bytes().all(|digit| matches!(digit, b'0'..=b'7'));
    }
    if let Some(digits) = text.strip_prefix("0x") {
        return digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_hexdigit());
    }
    let unsigned = unsigned(text);
    !matches!(unsigned, ".inf" | ".Inf" | ".INF") && !is_decimal(unsigned)
}

fn is_decimal(text: &str) -> bool {
    let digits = |part: &str| part.bytes().all(|digit| digit.is_ascii_digit());
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(unsigned(exponent))),
        None => (text, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    digits(whole)
        && digits(fraction)
        && !(whole.is_empty() && fraction.is_empty())
        && exponent.is_none_or(|exponent| !exponent.is_empty() && digits(exponent))
}

fn unsigned(text: &str) -> &str {
    text.strip_prefix(['-', '+']).unwrap_or(text)
}

/// Replaces escaped lone surrogates in the double-quoted scalar at the start of `text`.
///
/// npm writes such a code unit as an escape that no UTF-8 string can hold. Returns whether
/// the scalar changed. An escaped surrogate pair is left as it is, since replacing its
/// halves would change the character it encodes.
fn replace_lone_surrogates(text: &mut [u8]) -> bool {
    if text.first() != Some(&b'"') {
        return false;
    }
    let mut changed = false;
    let mut index = 1;
    loop {
        match text.get(index) {
            None | Some(b'"') => return changed,
            Some(b'\\') => (),
            Some(_) => {
                index += 1;
                continue;
            }
        }
        let (current, rest) = text
            .get_mut(index..)
            .unwrap_or_default()
            .split_at_mut_checked(ESCAPED_REPLACEMENT.len())
            .unwrap_or_default();
        match (surrogate(current), surrogate(rest)) {
            (Some(Surrogate::High), Some(Surrogate::Low)) => return false,
            (Some(_), _) => {
                current.copy_from_slice(ESCAPED_REPLACEMENT);
                changed = true;
                index += ESCAPED_REPLACEMENT.len();
            }
            (None, _) => index += 2,
        }
    }
}

enum Surrogate {
    High,
    Low,
}

fn surrogate(escape: &[u8]) -> Option<Surrogate> {
    match escape {
        [b'\\', b'u', b'd' | b'D', kind, third, fourth, ..]
            if third.is_ascii_hexdigit() && fourth.is_ascii_hexdigit() =>
        {
            match kind {
                b'8' | b'9' | b'a' | b'b' | b'A' | b'B' => Some(Surrogate::High),
                b'c'..=b'f' | b'C'..=b'F' => Some(Surrogate::Low),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use ix_trace_rs::trace;

    use super::{Secrets, Zeroizing, decode, encode, read_fixed};
    use crate::SecretsErrorCode;

    fn text(yaml: &str) -> Result<Secrets, SecretsErrorCode> {
        decode(Zeroizing::new(yaml.as_bytes().to_vec())).map_err(|error| error.code())
    }

    #[test]
    #[trace("FR-080-AC-14")]
    fn plain_scalars_follow_the_core_schema() {
        for value in [
            "0b1010", "-0x1f", "+0x1", "+0o7", "0x", "0o8", "1_000", "1:30", ".", "1e", "e5",
            "1.2.3", "-a", "yes", "nan",
        ] {
            let secrets = text(&format!("name: {value}\n")).expect("core-schema string");
            assert_eq!(
                secrets.0.get("name").map(|value| value.as_str()),
                Some(value)
            );
        }
        for value in [
            "9", "-9", "+9", "0123", "0o17", "0x1F", "1.5", "1.", ".5", "1e5", "1.5E-3", ".inf",
            "-.INF", ".NaN", "null", "~", "", "True", "false", "!!int 9", "!other x", "*x", "[a]",
        ] {
            assert_eq!(
                text(&format!("name: {value}\n")).err(),
                Some(SecretsErrorCode::CiphertextInvalid),
                "{value}"
            );
        }
        let tagged = text("name: !!str 9\n").expect("explicit string tag");
        assert_eq!(tagged.0.get("name").map(|value| value.as_str()), Some("9"));
    }

    #[test]
    #[trace("FR-080-AC-14")]
    fn only_lone_surrogate_escapes_in_double_quotes_are_replaced() {
        let secrets = text(concat!(
            "literal: \\ud800\n",
            "single: '\\ud800'\n",
            "escaped: \"\\\\ud800\"\n",
            "first: \"\\ud800\\\"\\udfff: x\"\n",
            "other: kept\n",
            "last: \"a\\nb\\uD800\"\n",
        ))
        .expect("one malformed value does not hide its namespace");
        for (name, value) in [
            ("literal", "\\ud800"),
            ("single", "\\ud800"),
            ("escaped", "\\ud800"),
            ("first", "\u{fffd}\"\u{fffd}: x"),
            ("other", "kept"),
            ("last", "a\nb\u{fffd}"),
        ] {
            assert_eq!(
                secrets.0.get(name).map(|value| value.as_str()),
                Some(value),
                "{name}"
            );
        }
        for malformed in [
            "name: \"\\ud83d\\ude00\"\n",
            "name: \"\\ud800\n",
            "name: \"\\q\"\n",
        ] {
            assert_eq!(
                text(malformed).err(),
                Some(SecretsErrorCode::CiphertextInvalid)
            );
        }
    }

    #[test]
    #[trace("FR-080-AC-14")]
    fn byte_order_marks_after_the_start_are_ordinary_characters() {
        let secrets = text(concat!(
            "\u{feff}leading: \u{feff}x\n",
            "embedded: a\u{feff}\u{feff}b\n",
            "alone: \u{feff}\n",
            "quoted: \"\u{feff}\\ufeff\\ud800\"\n",
            "block: |-\n  one\n  \u{feff}two\n",
            "private: \u{e000}\n",
            "escaped: \"\\uE001 \\U0000e002\"\n",
        ))
        .expect("marks do not hide a namespace");
        for (name, value) in [
            ("leading", "\u{feff}x"),
            ("embedded", "a\u{feff}\u{feff}b"),
            ("alone", "\u{feff}"),
            ("quoted", "\u{feff}\u{feff}\u{fffd}"),
            ("block", "one\n\u{feff}two"),
            ("private", "\u{e000}"),
            ("escaped", "\u{e001} \u{e002}"),
        ] {
            assert_eq!(
                secrets.0.get(name).map(|value| value.as_str()),
                Some(value),
                "{name}"
            );
        }
        assert!(text("\u{feff}").expect("empty text").0.is_empty());
        assert!(text("na\u{feff}me: x\n").is_err());
    }

    #[test]
    #[trace("FR-080-AC-2")]
    fn documents_other_than_one_string_mapping_are_refused() {
        assert!(text("").expect("npm reads an empty blob").0.is_empty());
        assert!(text("{}\n").expect("empty mapping").0.is_empty());
        for malformed in [
            "\n",
            "[first, second]\n",
            "name: a\nname: b\n",
            "name: a\n---\nname: b\n",
            "Name: a\n",
            "name: {a: b}\n",
            "name: a\nother: [\n",
        ] {
            assert_eq!(
                text(malformed).err(),
                Some(SecretsErrorCode::CiphertextInvalid),
                "{malformed}"
            );
        }
        assert!(decode(Zeroizing::new(vec![b'a', b':', b' ', 0xff])).is_err());
    }

    #[test]
    fn plaintext_buffers_are_allocated_once_and_round_trip() {
        let mut secrets = Secrets::default();
        for (name, value) in [
            ("ambiguous", "0b1010".to_owned()),
            (
                "control",
                "\u{0}\t\r\n\u{7f}\u{85}\u{2028}\u{feff}\"\\".to_owned(),
            ),
            ("long", "x: \u{1f600} ".repeat(20_000)),
            ("number", "9".to_owned()),
        ] {
            secrets.0.insert(name.to_owned(), Zeroizing::new(value));
        }
        let plain = encode(&secrets).expect("bounded text");
        assert_eq!(plain.capacity(), plain.len());
        let decoded = decode(plain).expect("own encoding");
        assert_eq!(decoded.0, secrets.0);

        let source = [7_u8; 100];
        let read = read_fixed(&source[..], 101)
            .expect("memory read")
            .expect("spare capacity");
        assert_eq!((read.len(), read.capacity()), (100, 101));
        assert!(read_fixed(&source[..], 100).expect("memory read").is_none());
    }
}
