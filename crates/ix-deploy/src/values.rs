// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Operator values and umbrella child projection (FR-108).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use ix_marketplace::lifecycle::MAX_DEPLOYMENT_INPUT_BYTES;
use ix_trace_rs::implements;
use serde::Deserializer;
use serde::de::{
    DeserializeOwned, DeserializeSeed, EnumAccess, Error, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use yaml_serde::{Mapping, Value};

use crate::DeployError;
use crate::error::invalid;
use crate::scalars::{for_helm, from_helm};

pub(crate) const MAX_INPUT: u64 = MAX_DEPLOYMENT_INPUT_BYTES as u64;

/// Largest number of nodes in one decoded document, with every alias expanded.
const MAX_NODES: usize = 100_000;

/// An admitted YAML values mapping. Contents are private provider input.
#[derive(Clone)]
pub struct Values(Mapping);

impl Values {
    /// Read a YAML mapping from invocation-owned bytes.
    ///
    /// # Errors
    /// Refuses malformed values, duplicate keys, non-mapping documents and aliases that
    /// expand past the limit.
    pub fn parse(bytes: &[u8]) -> Result<Self, DeployError> {
        match decode_for_helm(bytes) {
            Some(Value::Mapping(mapping)) => Ok(Self(mapping)),
            _ => Err(invalid(
                "Helm values must be a YAML mapping within the expansion limit.",
            )),
        }
    }

    pub(crate) fn child(&self, child: &str) -> Result<Option<Self>, DeployError> {
        let mut layer = Mapping::new();
        let global_key = Value::String("global".to_owned());
        if let Some(global) = self.0.get(&global_key) {
            if !global.is_mapping() {
                return Err(invalid("The global values projection must be a mapping."));
            }
            layer.insert(global_key, global.clone());
        }
        match self.0.get(Value::String(child.to_owned())) {
            Some(Value::Mapping(mapping)) => layer.extend(mapping.clone()),
            None | Some(Value::Null) => (),
            _ => return Err(invalid("The child values projection must be a mapping.")),
        }
        Ok((!layer.is_empty()).then_some(Self(layer)))
    }

    /// Text at a path of mapping keys.
    pub(crate) fn text(&self, path: &[&str]) -> Option<&str> {
        let key = |name: &str| Value::String(name.to_owned());
        let (last, parents) = path.split_last()?;
        let mut mapping = &self.0;
        for parent in parents {
            mapping = mapping.get(key(parent))?.as_mapping()?;
        }
        mapping.get(key(last))?.as_str()
    }

    pub(crate) fn yaml(&self) -> Result<Vec<u8>, DeployError> {
        yaml_serde::to_string(&self.0)
            .ok()
            .and_then(|text| for_helm(&text))
            .map(String::into_bytes)
            .ok_or_else(|| invalid("Helm values cannot be encoded."))
    }
}

/// Load an optional site values file without retaining a mutable caller path as input.
///
/// # Errors
/// Reports the path for an invalid, unreadable or non-mapping site values file.
#[implements("FR-108-AC-1", "FR-108-AC-2")]
pub fn read_values(path: &Path) -> Result<Option<Values>, DeployError> {
    let failure = || {
        invalid(format!(
            "Invalid or unreadable values file {}.",
            path.display()
        ))
    };
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(failure()),
    };
    if !metadata.is_file() {
        return Err(failure());
    }
    let bytes = read_bounded(path).map_err(|_| failure())?;
    Values::parse(&bytes).map(Some).map_err(|_| failure())
}

pub(crate) fn read_bounded(path: &Path) -> Result<Vec<u8>, DeployError> {
    let fail = || invalid("A required input is unreadable or exceeds the input limit.");
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| fail())?
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| fail())?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(fail());
    }
    Ok(bytes)
}

pub(crate) fn strings(settings: &BTreeMap<String, String>) -> Result<Vec<String>, DeployError> {
    let mut args = Vec::new();
    for (key, value) in settings {
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-[]_".contains(&byte))
            || value.chars().any(char::is_control)
        {
            return Err(invalid("A computed Helm setting has invalid characters."));
        }
        let escaped = value
            .replace('\\', "\\\\")
            .replace(',', "\\,")
            .replace('{', "\\{")
            .replace('}', "\\}");
        args.push("--set-string".to_owned());
        args.push(format!("{key}={escaped}"));
    }
    Ok(args)
}

pub(crate) fn auth_service(
    settings: &mut BTreeMap<String, String>,
    prefix: &str,
    audience: Option<&str>,
) {
    if let Some(audience) = audience {
        settings.insert(
            format!("{prefix}ix-service.config.enabled"),
            "true".to_owned(),
        );
        settings.insert(
            format!("{prefix}ix-service.config.data.AUTH_CLIENT_AUDIENCE_ALLOWLIST"),
            audience.to_owned(),
        );
    }
}

/// Decode one YAML document after measuring its expanded size.
///
/// The parser copies an anchored node for every alias, so the input size alone does not
/// bound the decoded size.
#[implements("FR-181-AC-3")]
pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let mut budget = Budget {
        nodes: MAX_NODES,
        text: MAX_DEPLOYMENT_INPUT_BYTES,
    };
    (&mut budget)
        .deserialize(yaml_serde::Deserializer::from_slice(bytes))
        .ok()?;
    yaml_serde::from_slice(bytes).ok()
}

/// Decode one document of a chart or a values file with the scalar rules of Helm.
#[implements("FR-108-AC-4", "FR-160-AC-11")]
pub(crate) fn decode_for_helm(bytes: &[u8]) -> Option<Value> {
    decode(from_helm(std::str::from_utf8(bytes).ok()?)?.as_bytes())
}

/// What an expanded document may still hold. Visiting it builds nothing.
struct Budget {
    nodes: usize,
    text: usize,
}

impl Budget {
    fn charge<E: Error>(&mut self, text: usize) -> Result<(), E> {
        self.nodes
            .checked_sub(1)
            .zip(self.text.checked_sub(text))
            .map(|(nodes, text)| *self = Self { nodes, text })
            .ok_or_else(|| E::custom("the expanded document is too large"))
    }
}

impl<'de> DeserializeSeed<'de> for &mut Budget {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for &mut Budget {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a YAML value")
    }

    fn visit_unit<E: Error>(self) -> Result<(), E> {
        self.charge(0)
    }

    fn visit_none<E: Error>(self) -> Result<(), E> {
        self.charge(0)
    }

    fn visit_bool<E: Error>(self, _: bool) -> Result<(), E> {
        self.charge(0)
    }

    fn visit_i64<E: Error>(self, _: i64) -> Result<(), E> {
        self.charge(0)
    }

    fn visit_u64<E: Error>(self, _: u64) -> Result<(), E> {
        self.charge(0)
    }

    fn visit_f64<E: Error>(self, _: f64) -> Result<(), E> {
        self.charge(0)
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<(), E> {
        self.charge(text.len())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        self.charge(0)?;
        while items.next_element_seed(&mut *self)?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<(), A::Error> {
        self.charge(0)?;
        while entries.next_key_seed(&mut *self)?.is_some() {
            entries.next_value_seed(&mut *self)?;
        }
        Ok(())
    }

    fn visit_enum<A: EnumAccess<'de>>(self, tagged: A) -> Result<(), A::Error> {
        let (tag, content) = tagged.variant::<String>()?;
        self.charge(tag.len())?;
        content.newtype_variant_seed(self)
    }
}
