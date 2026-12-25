// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Age and YAML codecs for the existing per-namespace wire format.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};

use age::secrecy::ExposeSecret;
use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::address::valid_component;
use crate::{SecretsError, SecretsErrorCode};

pub(super) const MAX_IDENTITY: u64 = 4 * 1024;
pub(super) const MAX_BLOB: u64 = 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Secrets(pub(super) BTreeMap<String, Zeroizing<String>>);

impl<'de> Deserialize<'de> for Secrets {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SecretsVisitor;

        impl<'de> Visitor<'de> for SecretsVisitor {
            type Value = Secrets;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an unambiguous map of credential names to strings")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Secrets, M::Error> {
                let mut values = BTreeMap::new();
                while let Some(name) = map.next_key::<YamlString>()? {
                    let name = name.0;
                    if !valid_component(&name) || values.contains_key(&name) {
                        return Err(de::Error::custom("invalid or duplicate credential name"));
                    }
                    values.insert(name, Zeroizing::new(map.next_value::<YamlString>()?.0));
                }
                Ok(Secrets(values))
            }
        }

        deserializer.deserialize_map(SecretsVisitor)
    }
}

impl Serialize for Secrets {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in &self.0 {
            map.serialize_entry(name, value.as_str())?;
        }
        map.end()
    }
}

struct YamlString(String);

impl<'de> Deserialize<'de> for YamlString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StringVisitor;

        impl Visitor<'_> for StringVisitor {
            type Value = YamlString;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a YAML string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(YamlString(value.to_owned()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(YamlString(value))
            }
        }

        deserializer.deserialize_any(StringVisitor)
    }
}

pub(super) fn parse_identity(bytes: &[u8]) -> Result<age::x25519::Identity, SecretsError> {
    std::str::from_utf8(bytes)
        .map_err(|_| SecretsErrorCode::IdentityInvalid)?
        .trim()
        .parse()
        .map_err(|_| SecretsErrorCode::IdentityInvalid.into())
}

pub(super) fn identity_bytes(identity: &age::x25519::Identity) -> Zeroizing<Vec<u8>> {
    let serialized = identity.to_string();
    let mut bytes = Zeroizing::new(serialized.expose_secret().as_bytes().to_vec());
    bytes.push(b'\n');
    bytes
}

pub(super) fn decrypt(
    binary: &[u8],
    identity: &age::x25519::Identity,
) -> Result<Secrets, SecretsError> {
    let failure = |_| SecretsErrorCode::CiphertextInvalid;
    let decryptor = age::Decryptor::new(binary).map_err(failure)?;
    let reader = decryptor
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(failure)?;
    let mut plaintext = Zeroizing::new(Vec::new());
    reader
        .take(MAX_BLOB + 1)
        .read_to_end(&mut plaintext)
        .map_err(|_| SecretsErrorCode::CiphertextInvalid)?;
    check_limit(&plaintext)?;
    serde_yaml_ng::from_slice(&plaintext).map_err(|_| SecretsErrorCode::CiphertextInvalid.into())
}

pub(super) fn encrypt(
    secrets: &Secrets,
    identity: &age::x25519::Identity,
) -> Result<Vec<u8>, SecretsError> {
    let mut plain = LimitedPlaintext {
        bytes: Zeroizing::new(Vec::new()),
        exceeded: false,
    };
    serde_yaml_ng::to_writer(&mut plain, secrets).map_err(|_| {
        if plain.exceeded {
            SecretsErrorCode::AgeLimit
        } else {
            SecretsErrorCode::AgeWriteFailed
        }
    })?;
    let recipient = identity.to_public();
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    let mut ciphertext = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut ciphertext)
        .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    writer
        .write_all(&plain.bytes)
        .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    writer
        .finish()
        .map_err(|_| SecretsErrorCode::AgeWriteFailed)?;
    check_limit(&ciphertext)?;
    Ok(ciphertext)
}

fn check_limit(bytes: &[u8]) -> Result<(), SecretsError> {
    if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_BLOB) {
        return Err(SecretsErrorCode::AgeLimit.into());
    }
    Ok(())
}

struct LimitedPlaintext {
    bytes: Zeroizing<Vec<u8>>,
    exceeded: bool,
}

impl Write for LimitedPlaintext {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let size = self.bytes.len().saturating_add(bytes.len());
        if u64::try_from(size).map_or(true, |size| size > MAX_BLOB) {
            self.exceeded = true;
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
