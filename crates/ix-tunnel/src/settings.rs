// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Tunnel settings and name-only legacy intent of one invocation (FR-121, FR-126).

use std::collections::BTreeMap;

use ix_config::{ConfigSnapshot, ConfigStore, Origin};
use ix_deploy::ReleaseName;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Error, TunnelDomain};

const NAMESPACE: &str = "local";
const EXPOSED: &str = "tunnel.exposed";

/// The exact value of a `tunnel.exposed` entry written by the npm command.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyEntry {
    /// Explicit host name, or `None` for the derived name.
    pub hostname: Option<String>,
}

/// Captured tunnel settings with write access to the shared legacy entries.
pub struct Settings<'a> {
    store: &'a ConfigStore<'a>,
    domain: String,
    auto_start: bool,
    legacy: BTreeMap<String, LegacyEntry>,
    foreign: Vec<String>,
}

impl<'a> Settings<'a> {
    /// Capture the settings of a resolved local snapshot.
    ///
    /// # Errors
    /// Returns a state failure when the snapshot lacks the tunnel schema.
    pub fn capture(store: &'a ConfigStore<'a>, snapshot: &ConfigSnapshot) -> Result<Self, Error> {
        let missing = || Error::invalid("The local tunnel settings are unavailable.");
        let domain = snapshot
            .get("tunnel.baseDomain")
            .and_then(Value::as_str)
            .ok_or_else(missing)?
            .to_owned();
        let exposed = snapshot.get(EXPOSED).cloned().ok_or_else(missing)?;
        let legacy: BTreeMap<String, LegacyEntry> =
            serde_json::from_value(exposed).map_err(|_| missing())?;
        let foreign = legacy
            .keys()
            .filter(|name| {
                snapshot
                    .origins(&format!("{EXPOSED}.{name}"))
                    .iter()
                    .any(|origin| !matches!(origin, Origin::User | Origin::Default))
            })
            .cloned()
            .collect();
        Ok(Self {
            store,
            domain,
            auto_start: snapshot.get("tunnel.autoStart").and_then(Value::as_bool) == Some(true),
            legacy,
            foreign,
        })
    }

    /// The configured or default tunnel domain as stored.
    #[must_use]
    pub fn domain_text(&self) -> &str {
        &self.domain
    }

    /// Whether cluster start reconciles the tunnel.
    #[must_use]
    pub const fn auto_start(&self) -> bool {
        self.auto_start
    }

    /// The tunnel domain in the form required for a public route.
    ///
    /// # Errors
    /// Returns invalid for a stored value that the legacy grammar allows and DNS does not.
    pub fn domain(&self) -> Result<TunnelDomain, Error> {
        TunnelDomain::try_new(&self.domain)
    }

    pub(crate) const fn legacy(&self) -> &BTreeMap<String, LegacyEntry> {
        &self.legacy
    }

    /// Require the shared entry to still hold the captured value.
    #[implements("FR-126-AC-2", "FR-128-AC-1")]
    pub(crate) fn verify_legacy(&self, name: &ReleaseName) -> Result<(), Error> {
        self.check(name, false)
    }

    /// Remove the shared entry if it still holds the captured value.
    #[implements("FR-128-AC-1")]
    pub(crate) fn clear_legacy(&self, name: &ReleaseName) -> Result<(), Error> {
        self.check(name, true)
    }

    fn check(&self, name: &ReleaseName, remove: bool) -> Result<(), Error> {
        if self.foreign.iter().any(|entry| entry == name.as_str()) {
            return Err(Error::conflict(format!(
                "The legacy tunnel entry `{}` comes from the project settings. Remove it there first.",
                name.as_str()
            )));
        }
        let expected = self
            .legacy
            .get(name.as_str())
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| Error::invalid("The local tunnel settings are unavailable."))?;
        self.store
            .check_entry(NAMESPACE, EXPOSED, name.as_str(), expected.as_ref(), remove)
            .map_err(|error| {
                if error.code() == ix_config::ErrorCode::EditConflict {
                    Error::conflict(format!(
                        "The legacy tunnel entry `{}` changed. Run the command again.",
                        name.as_str()
                    ))
                } else {
                    error.into()
                }
            })
    }
}
