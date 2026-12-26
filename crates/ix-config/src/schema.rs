// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Namespaced schema declarations and validated document values (FR-075).

use std::fmt;
use std::sync::LazyLock;

use ix_trace_rs::implements;
use regex_lite::Regex;
use serde_json::{Map, Number, Value};

use crate::ConfigError;

pub(crate) type Document = Map<String, Value>;

/// Validated storage key for a registered configuration namespace.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct NamespaceId(&'static str);

impl NamespaceId {
    /// Admit a static owner-defined ID.
    ///
    /// # Errors
    /// Returns an error if the name is not a legacy namespace ID.
    pub fn new(name: &'static str) -> Result<Self, ConfigError> {
        if !Self::is_valid(name) {
            return Err(ConfigError::InvalidDeclaration("namespace ID"));
        }
        Ok(Self(name))
    }

    pub(crate) const fn builtin(name: &'static str) -> Self {
        Self(name)
    }

    /// Name used in paths and CLI selection.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }

    /// Check a discovered filename stem without registering it.
    #[must_use]
    pub fn is_valid(name: &str) -> bool {
        let mut bytes = name.bytes();
        name.len() <= 64
            && bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
            && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    }
}

impl fmt::Display for NamespaceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

/// The type and validation rule for a configuration field.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum FieldKind {
    /// A YAML or command-line string.
    Text,
    /// A string accepted by the WHATWG URL parser.
    Url,
    /// An HTTP or HTTPS URL prefix per the local public-base-URL contract.
    HttpPrefix,
    /// A domain with at least two nonempty labels and no whitespace.
    Domain,
    /// A UTC ISO date-time string.
    UtcDateTime,
    /// A closed set of spelling-sensitive strings.
    Choice(&'static [&'static str]),
    /// A boolean that is set only by exact `true` or `false`. Any other stored value is false.
    ExactBoolean,
    /// A boolean or a case-insensitive true/false string.
    StrictBoolean,
    /// A finite, uncoerced YAML number.
    Number,
    /// A coerced integer with inclusive lower and optional upper limits.
    Integer(u64, Option<u64>),
    /// A TCP port number from 1 to 65535, or `auto`.
    Port,
    /// A field whose explicit null is valid.
    Nullable(&'static FieldKind),
    /// A list of values with the given minimum length.
    Array(&'static FieldKind, usize),
    /// A map with arbitrary string keys and values of one declared kind.
    Record(&'static FieldKind),
    /// Named fields, with a schema for additional keys when admitted by the owner.
    Object(&'static [Field], Option<&'static FieldKind>),
}

/// A field declaration shared by YAML, environment resolution and CLI edits.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    name: &'static str,
    kind: FieldKind,
    default_json: Option<&'static str>,
    env: Option<&'static str>,
    required: bool,
}

impl Field {
    /// Define a field with a static JSON default, or absent when omitted.
    #[must_use]
    pub const fn new(
        name: &'static str,
        kind: FieldKind,
        default_json: Option<&'static str>,
    ) -> Self {
        Self {
            name,
            kind,
            default_json,
            env: None,
            required: false,
        }
    }

    /// Bind a single environment variable as this field's scalar override.
    #[must_use]
    pub const fn with_env(mut self, name: &'static str) -> Self {
        self.env = Some(name);
        self
    }

    /// Require a value when the declared field has no default.
    #[must_use]
    pub const fn required(mut self) -> Self {
        self.required = true;
        self
    }
}

/// A registered owner's settings declaration.
#[derive(Clone, Copy, Debug)]
pub struct Namespace {
    id: NamespaceId,
    root: FieldKind,
}

impl Namespace {
    /// Create a schema from named fields and an optional additional-key type.
    #[must_use]
    pub const fn new(
        id: NamespaceId,
        fields: &'static [Field],
        additional: Option<&'static FieldKind>,
    ) -> Self {
        Self {
            id,
            root: FieldKind::Object(fields, additional),
        }
    }

    /// Namespace ID selected by commands and diagnostic reports.
    #[must_use]
    pub const fn id(self) -> NamespaceId {
        self.id
    }

    /// Dot-notated schema field paths, with dynamic maps represented as a unit.
    #[must_use]
    pub fn field_paths(self) -> Vec<String> {
        let mut paths = Vec::new();
        self.root.collect_paths(&mut Vec::new(), &mut paths);
        paths
    }

    #[implements("FR-075-AC-4", "FR-075-AC-5")]
    pub(crate) fn validate(self, document: Document) -> Result<Document, ConfigError> {
        let Value::Object(validated) = self
            .root
            .validate(Value::Object(document), &mut Vec::new())?
        else {
            return Err(ConfigError::InvalidDeclaration(self.id.as_str()));
        };
        Ok(validated)
    }

    pub(crate) fn bindings(self) -> Vec<(Vec<&'static str>, &'static str)> {
        let mut bindings = Vec::new();
        self.root.collect_bindings(&mut Vec::new(), &mut bindings);
        bindings
    }

    pub(crate) fn parse_edit(self, key: &[&str], raw: &str) -> Result<Value, ConfigError> {
        let mut kind = self.root;
        for part in key {
            kind = kind
                .child(part)
                .ok_or_else(|| ConfigError::field(key, "unknown field"))?;
        }
        let value = if kind.is_complex() {
            serde_json::from_str(raw)
                .map_err(|_| ConfigError::field(key, "expected a JSON collection"))?
        } else {
            kind.scalar(raw)
        };
        if !kind.admits_edit(&value) {
            return Err(ConfigError::field(
                key,
                FieldKind::ExactBoolean.expectation(),
            ));
        }
        kind.validate(value, &mut key.to_vec())
    }

    /// Interpret an environment value for a declared scalar field.
    pub(crate) fn environment_value(self, key: &[&str], raw: &str) -> Value {
        key.iter()
            .try_fold(self.root, |kind, part| kind.child(part))
            .map_or_else(|| Value::String(raw.into()), |kind| kind.scalar(raw))
    }
}

impl FieldKind {
    fn collect_paths(self, path: &mut Vec<&'static str>, paths: &mut Vec<String>) {
        match self {
            Self::Object(fields, _) => {
                for field in fields {
                    path.push(field.name);
                    field.kind.collect_paths(path, paths);
                    path.pop();
                }
            }
            _ => paths.push(path.join(".")),
        }
    }

    fn child(self, key: &str) -> Option<Self> {
        match self {
            Self::Object(fields, additional) => fields
                .iter()
                .find(|field| field.name == key)
                .map(|field| field.kind)
                .or(additional.copied()),
            Self::Record(kind) => Some(*kind),
            Self::Nullable(kind) => kind.child(key),
            _ => None,
        }
    }

    /// Text from an argument or the environment, where only an exact boolean has literals.
    #[implements("FR-075-AC-6", "FR-087-AC-7")]
    fn scalar(self, raw: &str) -> Value {
        match (self, raw) {
            (Self::ExactBoolean, "true") => Value::Bool(true),
            (Self::ExactBoolean, "false") => Value::Bool(false),
            _ => Value::String(raw.into()),
        }
    }

    /// Whether an edit supplies a boolean for every exact boolean field.
    #[implements("FR-075-AC-6", "FR-087-AC-7")]
    fn admits_edit(self, value: &Value) -> bool {
        match self {
            Self::ExactBoolean => value.is_boolean(),
            Self::Object(fields, _) => fields.iter().all(|field| {
                value
                    .get(field.name)
                    .is_none_or(|value| field.kind.admits_edit(value))
            }),
            _ => true,
        }
    }

    fn is_complex(self) -> bool {
        match self {
            Self::Object(..) | Self::Record(_) | Self::Array(..) => true,
            Self::Nullable(kind) => kind.is_complex(),
            _ => false,
        }
    }

    fn collect_bindings(
        self,
        path: &mut Vec<&'static str>,
        bindings: &mut Vec<(Vec<&'static str>, &'static str)>,
    ) {
        if let Self::Object(fields, _) = self {
            for field in fields {
                path.push(field.name);
                if let Some(name) = field.env {
                    bindings.push((path.clone(), name));
                }
                field.kind.collect_bindings(path, bindings);
                path.pop();
            }
        }
    }

    fn validate(self, value: Value, path: &mut Vec<&str>) -> Result<Value, ConfigError> {
        let valid = match (self, value) {
            (Self::Nullable(_), Value::Null) => Value::Null,
            (Self::Nullable(kind), value) => kind.validate(value, path)?,
            (Self::Text, Value::String(text)) => Value::String(text),
            (Self::Url, Value::String(text)) if url::Url::parse(&text).is_ok() => {
                Value::String(text)
            }
            (Self::HttpPrefix, Value::String(text)) if http_prefix(&text) => Value::String(text),
            (Self::Domain, Value::String(text)) if is_domain(&text) => Value::String(text),
            (Self::UtcDateTime, Value::String(text)) if utc_date_time(&text) => Value::String(text),
            (Self::Choice(choices), Value::String(text)) if choices.contains(&text.as_str()) => {
                Value::String(text)
            }
            (Self::ExactBoolean, value) => Value::Bool(value == Value::Bool(true)),
            (Self::StrictBoolean, Value::Bool(value)) => Value::Bool(value),
            (Self::StrictBoolean, Value::String(text))
                if text.trim().eq_ignore_ascii_case("true") =>
            {
                Value::Bool(true)
            }
            (Self::StrictBoolean, Value::String(text))
                if text.trim().eq_ignore_ascii_case("false") =>
            {
                Value::Bool(false)
            }
            (Self::Number, Value::Number(number)) => Value::Number(number),
            (Self::Integer(min, max), value) => Value::Number(
                integer(&value, min, max)
                    .ok_or_else(|| ConfigError::field(path, "expected an integer in range"))?,
            ),
            (Self::Port, Value::String(text)) if text == "auto" => Value::String(text),
            (Self::Port, value @ (Value::Number(_) | Value::String(_))) => Value::Number(
                integer(&value, 1, Some(u64::from(u16::MAX)))
                    .ok_or_else(|| ConfigError::field(path, self.expectation()))?,
            ),
            (Self::Array(item, min), Value::Array(items)) if items.len() >= min => {
                let mut validated = Vec::with_capacity(items.len());
                for item_value in items {
                    validated.push(item.validate(item_value, path)?);
                }
                Value::Array(validated)
            }
            (Self::Record(kind), Value::Object(record)) => {
                let mut validated = Document::new();
                for (key, value) in record {
                    let mut item_path = path.clone();
                    item_path.push(&key);
                    validated.insert(key.clone(), kind.validate(value, &mut item_path)?);
                }
                Value::Object(validated)
            }
            (Self::Object(fields, additional), Value::Object(document)) => {
                Value::Object(validate_object(fields, additional, document, path)?)
            }
            _ => return Err(ConfigError::field(path, self.expectation())),
        };
        Ok(valid)
    }

    const fn expectation(self) -> &'static str {
        match self {
            Self::Text => "expected text",
            Self::Url => "expected a URL",
            Self::HttpPrefix => "expected an http:// or https:// URL",
            Self::Domain => "expected a domain with at least two labels",
            Self::UtcDateTime => "expected a UTC ISO date and time",
            Self::Choice(_) => "expected a declared value",
            Self::ExactBoolean | Self::StrictBoolean => "expected true or false",
            Self::Number | Self::Integer(..) => "expected a number",
            Self::Port => "expected auto or a port from 1 to 65535",
            Self::Nullable(kind) => kind.expectation(),
            Self::Array(..) => "expected a list of the required length",
            Self::Record(_) | Self::Object(..) => "expected a mapping",
        }
    }
}

fn validate_object(
    fields: &'static [Field],
    additional: Option<&FieldKind>,
    mut document: Document,
    path: &mut Vec<&str>,
) -> Result<Document, ConfigError> {
    let mut validated = Document::new();
    for field in fields {
        path.push(field.name);
        let value = match (document.remove(field.name), field.default_json) {
            (Some(value), _) => value,
            (None, Some(default)) => serde_json::from_str(default)
                .map_err(|_| ConfigError::InvalidDeclaration(field.name))?,
            (None, None) if field.required => {
                return Err(ConfigError::field(path, "required field"));
            }
            (None, None) => {
                path.pop();
                continue;
            }
        };
        let value = field.kind.validate(value, path)?;
        path.pop();
        validated.insert(field.name.into(), value);
    }
    for (key, value) in document {
        let mut item_path = path.clone();
        item_path.push(&key);
        let kind = additional.ok_or_else(|| ConfigError::field(&item_path, "unknown field"))?;
        let value = kind.validate(value, &mut item_path)?;
        validated.insert(key, value);
    }
    Ok(validated)
}

fn integer(value: &Value, min: u64, max: Option<u64>) -> Option<Number> {
    const MAX_SAFE: u64 = 9_007_199_254_740_991;
    let max = max.unwrap_or(MAX_SAFE).min(MAX_SAFE);
    let exact = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    };
    if let Some(number) = exact {
        return (min..=max).contains(&number).then(|| number.into());
    }
    let number = match value {
        Value::Number(number) => number.as_f64()?,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::String(text) => legacy_number(text)?,
        _ => return None,
    };
    if number.fract() != 0.0 {
        return None;
    }
    let integral = format!("{number:.0}").parse::<u64>().ok()?;
    (min..=max).contains(&integral).then(|| integral.into())
}

fn legacy_number(text: &str) -> Option<f64> {
    let text = text.trim();
    for (prefixes, radix) in [(["0x", "0X"], 16), (["0o", "0O"], 8), (["0b", "0B"], 2)] {
        if let Some(digits) = prefixes.iter().find_map(|prefix| text.strip_prefix(prefix)) {
            let number = u64::from_str_radix(digits, radix).ok()?;
            #[allow(
                clippy::cast_precision_loss,
                reason = "legacy JavaScript numeric coercion uses f64"
            )]
            return Some(number as f64);
        }
    }
    text.parse().ok()
}

pub(crate) fn is_domain(text: &str) -> bool {
    !text.chars().any(char::is_whitespace)
        && text
            .split('.')
            .filter(|part| !part.is_empty())
            .take(2)
            .count()
            == 2
}

pub(crate) fn http_prefix(text: &str) -> bool {
    text.starts_with("https://") || text.starts_with("http://")
}

fn utc_date_time(text: &str) -> bool {
    static FORMAT: LazyLock<Result<Regex, regex_lite::Error>> = LazyLock::new(|| {
        Regex::new(
            r"^([0-9]{4})-(0[1-9]|1[0-2])-([0-9]{2})T([01][0-9]|2[0-3]):[0-5][0-9](?::[0-5][0-9](?:\.[0-9]+)?)?Z$",
        )
    });
    let Some(parts) = FORMAT
        .as_ref()
        .ok()
        .and_then(|pattern| pattern.captures(text))
    else {
        return false;
    };
    let parse = |index| {
        parts
            .get(index)
            .and_then(|part| part.as_str().parse::<u16>().ok())
    };
    let (Some(year), Some(month), Some(day)) = (parse(1), parse(2), parse(3)) else {
        return false;
    };
    let days = match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    (1..=days).contains(&day)
}
