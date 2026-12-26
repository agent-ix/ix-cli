// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Invocation settings and legacy namespace storage (FR-075, FR-076).

#![forbid(unsafe_code)]

mod error;
mod legacy;
mod roots;
mod schema;
mod snapshot;
mod storage;

pub use error::{ConfigError, ErrorCode};
pub use legacy::{CLUSTERS, CORE, ClusterPorts, LOCAL, LocalIngress, UPDATE};
pub use roots::{ConfigRoots, Environment};
pub use schema::{Field, FieldKind, Namespace, NamespaceId};
pub use snapshot::{ConfigSnapshot, FileState, FlagOverride, Incident, LayerFile, Origin};
pub use storage::{ConfigStore, MAX_CONFIG_FILE_BYTES, OwnerFile};

use ix_trace_rs::implements;

/// Reads the operator's explicit YAML consent from verified configuration bytes.
///
/// The caller supplies the protected file contents. General settings coercions
/// and project or environment precedence do not apply to this field.
#[implements("FR-087-AC-2")]
pub fn telemetry_opt_in(bytes: &[u8]) -> bool {
    let Ok(document) = yaml_serde::from_slice::<yaml_serde::Value>(bytes) else {
        return false;
    };
    document
        .get("telemetry")
        .and_then(|section| section.get("enabled"))
        .and_then(yaml_serde::Value::as_bool)
        == Some(true)
}
