// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Validated public host names (FR-121, FR-127).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Error;

fn valid(name: &str) -> bool {
    let label = |label: &str| {
        let edge = |byte: Option<&u8>| {
            byte.is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        };
        let bytes = label.as_bytes();
        label.len() <= 63
            && edge(bytes.first())
            && edge(bytes.last())
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
    };
    name.len() <= 253
        && name.contains('.')
        && name.split('.').all(label)
        // A numeric last label would be an IP address, not a DNS name.
        && name
            .rsplit('.')
            .next()
            .is_some_and(|last| last.bytes().any(|byte| byte.is_ascii_lowercase()))
}

/// A fully qualified lowercase DNS name with at least two labels.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct Hostname(String);

impl Hostname {
    /// Validate a complete host name.
    ///
    /// # Errors
    /// Returns invalid for a wildcard, address, uppercase, single-label or malformed name.
    pub fn try_new(name: &str) -> Result<Self, Error> {
        Self::try_from(name.to_owned())
    }

    /// The validated name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Hostname {
    type Error = Error;

    fn try_from(name: String) -> Result<Self, Error> {
        if valid(&name) {
            Ok(Self(name))
        } else {
            Err(Error::invalid(
                "Provide a fully qualified lowercase host name, such as app.example.dev.",
            ))
        }
    }
}

impl fmt::Display for Hostname {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The base domain whose subdomains the tunnel publishes.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct TunnelDomain(String);

impl TunnelDomain {
    /// Validate a multi-label DNS suffix.
    ///
    /// # Errors
    /// Returns invalid for a name that is not a lowercase DNS suffix with two or more labels.
    pub fn try_new(name: &str) -> Result<Self, Error> {
        Self::try_from(name.to_owned())
    }

    /// The validated suffix.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn host(&self, label: &str) -> Result<Hostname, Error> {
        Hostname::try_new(&format!("{label}.{}", self.0))
    }
}

impl TryFrom<String> for TunnelDomain {
    type Error = Error;

    fn try_from(name: String) -> Result<Self, Error> {
        if valid(&name) {
            Ok(Self(name))
        } else {
            Err(Error::invalid(
                "Provide a lowercase domain with at least two labels, such as example.dev.",
            ))
        }
    }
}

/// How an exposure chooses its public host name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesiredHost {
    /// The entry's full name under the configured tunnel domain at reconciliation time.
    Derived,
    /// One fixed host name.
    Explicit(Hostname),
}
