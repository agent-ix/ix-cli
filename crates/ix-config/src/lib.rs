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
pub use legacy::{CORE, LOCAL, LocalIngress, UPDATE};
pub use roots::{ConfigRoots, Environment};
pub use schema::{Field, FieldKind, Namespace, NamespaceId};
pub use snapshot::{ConfigSnapshot, FileState, FlagOverride, Incident, LayerFile, Origin};
pub use storage::{ConfigStore, OwnerFile};
