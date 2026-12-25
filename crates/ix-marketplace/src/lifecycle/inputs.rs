// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Presence of the configuration and secrets that a command route requires.

use std::io::{self, Read};
use std::path::PathBuf;

use ix_module::manifest::{CommandRoute, ConfigKind, ModuleManifest};
use ix_module::protocol::BrokerFailure;
use ix_trace_rs::implements;
use serde_json::{Map, Value};

use super::store::open_read;
use crate::storage::read_bounded;
use crate::{CatalogErrorCode, InstallScope};

const MAX_CONFIG_BYTES: usize = 1024 * 1024;

/// Answers whether a module secret exists, without reading its value.
pub trait ModuleSecrets {
    /// Returns whether `scope` stores a secret under the qualified ID.
    ///
    /// # Errors
    /// Returns the denial for a store that cannot answer.
    fn contains(&self, scope: &InstallScope, id: &str) -> Result<bool, BrokerFailure>;
}

/// A distribution without a secret store for modules.
#[derive(Clone, Copy, Debug)]
pub struct NoModuleSecrets;

impl ModuleSecrets for NoModuleSecrets {
    fn contains(&self, _scope: &InstallScope, _id: &str) -> Result<bool, BrokerFailure> {
        Ok(false)
    }
}

/// Confirms every requirement of the selected route.
#[implements("FR-132-AC-1", "FR-132-AC-2", "FR-132-AC-3", "FR-132-AC-4")]
pub(super) fn require_inputs(
    scope: &InstallScope,
    manifest: &ModuleManifest,
    route: &CommandRoute,
    secrets: &dyn ModuleSecrets,
) -> Result<(), BrokerFailure> {
    if !route.requires_config.is_empty() {
        let values = configuration(scope, manifest)?;
        let present = |name: &String| {
            manifest
                .config
                .iter()
                .find(|item| item.name == *name)
                .zip(values.get(name))
                .is_some_and(|(declared, value)| matches_kind(declared.kind, value))
        };
        if !route.requires_config.iter().all(present) {
            return Err(BrokerFailure::CapabilityDenied);
        }
    }
    for name in &route.requires_secrets {
        let id = format!("{}.{name}", manifest.id.storage_namespace());
        if !secrets.contains(scope, &id)? {
            return Err(BrokerFailure::CapabilityDenied);
        }
    }
    Ok(())
}

/// The file that holds a module's settings in one scope.
#[must_use]
pub fn module_config_file(scope: &InstallScope, namespace: &str) -> PathBuf {
    scope
        .project_root()
        .map_or_else(
            || scope.state_root().to_owned(),
            |project| project.join(".ix"),
        )
        .join("modules")
        .join(format!("{namespace}.json"))
}

fn configuration(
    scope: &InstallScope,
    manifest: &ModuleManifest,
) -> Result<Map<String, Value>, BrokerFailure> {
    let path = module_config_file(scope, &manifest.id.storage_namespace());
    let file = match open_read(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        // The open follows no link, so a link fails with a platform error.
        Err(error) if error.kind() == io::ErrorKind::InvalidData || path.is_symlink() => {
            return Err(BrokerFailure::StateInvalid);
        }
        Err(_) => return Err(BrokerFailure::StorageUnavailable),
    };
    settings(file)
}

fn settings(file: impl Read) -> Result<Map<String, Value>, BrokerFailure> {
    let bytes = read_bounded(file, MAX_CONFIG_BYTES).map_err(|error| match error.code() {
        CatalogErrorCode::IndexTooLarge => BrokerFailure::StateInvalid,
        _ => BrokerFailure::StorageUnavailable,
    })?;
    serde_json::from_slice(&bytes).map_err(|_| BrokerFailure::StateInvalid)
}

fn matches_kind(kind: ConfigKind, value: &Value) -> bool {
    match kind {
        ConfigKind::String => value.is_string(),
        ConfigKind::Boolean => value.is_boolean(),
        ConfigKind::Integer => value.is_i64() || value.is_u64(),
        ConfigKind::Float => value.is_number(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read};

    use ix_module::protocol::BrokerFailure;
    use ix_trace_rs::trace;

    use super::{MAX_CONFIG_BYTES, settings};

    /// A device that fails after the file was opened.
    struct Failing;

    impl Read for Failing {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("synthetic device failure"))
        }
    }

    #[trace("FR-132-AC-3", "FR-132-AC-4")]
    #[test]
    fn a_failed_read_is_distinct_from_invalid_content() {
        assert_eq!(settings(Failing), Err(BrokerFailure::StorageUnavailable));
        assert_eq!(
            settings(b"{".chain(Failing)),
            Err(BrokerFailure::StorageUnavailable)
        );
        let oversized = vec![b' '; MAX_CONFIG_BYTES + 1];
        assert_eq!(
            settings(oversized.as_slice()),
            Err(BrokerFailure::StateInvalid)
        );
        assert_eq!(settings(&b"[]"[..]), Err(BrokerFailure::StateInvalid));
        assert!(settings(&b"{}"[..]).is_ok_and(|values| values.is_empty()));
    }
}
