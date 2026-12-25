// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The two Kubernetes messages that Helm sends in protobuf form.
//!
//! A typed Kubernetes client encodes revision Secrets and their delete options this way.
//! The endpoint turns them into JSON, so one admission rule covers both forms. A field
//! that the endpoint does not know refuses the request.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_trace_rs::implements;
use serde_json::{Map, Value, json};

/// Media type of these messages.
pub(super) const PROTOBUF: &str = "application/vnd.kubernetes.protobuf";
const MAGIC: &[u8] = b"k8s\0";

enum Field<'b> {
    Number(u64),
    Bytes(&'b [u8]),
}

impl<'b> Field<'b> {
    const fn bytes(&self) -> Option<&'b [u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            Self::Number(_) => None,
        }
    }

    fn text(&self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    /// Whether the field holds the value that an unset field is sent with.
    const fn is_unset(&self) -> bool {
        match self {
            Self::Bytes(bytes) => bytes.is_empty(),
            Self::Number(number) => *number == 0,
        }
    }
}

fn varint(input: &mut &[u8]) -> Option<u64> {
    let mut value = 0_u64;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = input.split_first()?;
        *input = rest;
        let part = u64::from(byte & 0x7f);
        // The last byte holds only one bit of a 64-bit value.
        if shift == 63 && part > 1 {
            return None;
        }
        value |= part << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Every field of one message in its order.
fn fields(mut input: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
    let mut fields = Vec::new();
    while !input.is_empty() {
        let tag = varint(&mut input)?;
        let field = match tag & 7 {
            0 => Field::Number(varint(&mut input)?),
            2 => {
                let length = usize::try_from(varint(&mut input)?).ok()?;
                let (bytes, rest) = input.split_at_checked(length)?;
                input = rest;
                Field::Bytes(bytes)
            }
            _ => return None,
        };
        fields.push((tag >> 3, field));
    }
    Some(fields)
}

fn entry(
    field: &Field<'_>,
    value: impl Fn(&Field<'_>) -> Option<Value>,
) -> Option<(String, Value)> {
    let (mut name, mut content) = (None, None);
    for (number, field) in fields(field.bytes()?)? {
        match number {
            1 => name = field.text(),
            2 => content = value(&field),
            _ => return None,
        }
    }
    Some((name?, content?))
}

fn metadata(input: &[u8]) -> Option<Value> {
    const CREATED: u64 = 8;
    let text = |field: &Field<'_>| field.text().map(Value::from);
    let (mut labels, mut annotations) = (Map::new(), Map::new());
    let mut metadata = Map::new();
    for (number, field) in fields(input)? {
        let name = match number {
            1 => "name",
            3 => "namespace",
            5 => "uid",
            6 => "resourceVersion",
            11 => {
                let (key, value) = entry(&field, text)?;
                labels.insert(key, value);
                continue;
            }
            12 => {
                let (key, value) = entry(&field, text)?;
                annotations.insert(key, value);
                continue;
            }
            // The API server owns the creation time.
            CREATED => continue,
            _ if field.is_unset() => continue,
            _ => return None,
        };
        if !field.is_unset() {
            metadata.insert(name.to_owned(), text(&field)?);
        }
    }
    for (name, entries) in [("labels", labels), ("annotations", annotations)] {
        if !entries.is_empty() {
            metadata.insert(name.to_owned(), entries.into());
        }
    }
    Some(metadata.into())
}

fn secret(input: &[u8]) -> Option<Value> {
    let mut data = Map::new();
    let mut secret = json!({"apiVersion": "v1", "kind": "Secret"});
    let object = secret.as_object_mut()?;
    for (number, field) in fields(input)? {
        match number {
            1 => {
                object.insert("metadata".to_owned(), metadata(field.bytes()?)?);
            }
            2 => {
                let (key, value) =
                    entry(&field, |field| Some(STANDARD.encode(field.bytes()?).into()))?;
                data.insert(key, value);
            }
            3 => {
                object.insert("type".to_owned(), field.text()?.into());
            }
            _ => return None,
        }
    }
    object.insert("data".to_owned(), data.into());
    Some(secret)
}

fn delete_options(input: &[u8]) -> Option<Value> {
    let mut options = Map::new();
    for (number, field) in fields(input)? {
        match number {
            4 => options.insert("propagationPolicy".to_owned(), field.text()?.into()),
            _ => return None,
        };
    }
    Some(options.into())
}

/// Decode one supported message into its JSON form.
#[implements("FR-160-AC-9")]
pub(crate) fn decode(input: &[u8]) -> Option<Value> {
    let (mut kind, mut content) = (None, &[][..]);
    for (number, field) in fields(input.strip_prefix(MAGIC)?)? {
        match number {
            1 => {
                for (number, field) in fields(field.bytes()?)? {
                    if number == 2 {
                        kind = field.text();
                    }
                }
            }
            2 => content = field.bytes()?,
            _ if field.is_unset() => {}
            _ => return None,
        }
    }
    match kind.as_deref() {
        Some("Secret") => secret(content),
        Some("DeleteOptions") => delete_options(content),
        _ => None,
    }
}
