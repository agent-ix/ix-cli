// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! One exact release an operator approved in advance for unattended installs (FR-187).

use std::str::FromStr;

use ix_trace_rs::implements;
use semver::Version;

use crate::{CatalogError, CatalogErrorCode, ModuleId, ModuleOrigin, ResolutionLock};

/// A `<publisher>/<name>@<version>` approval. It names no range.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovedRelease {
    module: ModuleId,
    version: Version,
}

impl ApprovedRelease {
    /// Whether the lock's single requested root is exactly this release from a catalog.
    ///
    /// Linked content covers nothing, because a directory can claim any name and version.
    #[must_use]
    #[implements("FR-187-AC-2")]
    pub fn covers(&self, lock: &ResolutionLock) -> bool {
        matches!(lock.roots(), [root] if *root == self.module)
            && lock
                .artifacts()
                .iter()
                .all(|locked| locked.identity().origin() != ModuleOrigin::Linked)
            && lock.artifacts().iter().any(|locked| {
                let identity = locked.identity();
                identity.module == self.module && identity.version == self.version
            })
    }
}

impl FromStr for ApprovedRelease {
    type Err = CatalogError;

    #[implements("FR-187-AC-2")]
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            CatalogError::new(
                CatalogErrorCode::SelectionInvalid,
                "expected an approved release as publisher/name@version",
            )
        };
        let (module, version) = value.split_once('@').ok_or_else(invalid)?;
        let (publisher, name) = module.split_once('/').ok_or_else(invalid)?;
        Ok(Self {
            module: ModuleId::try_new(publisher, name).map_err(|_| invalid())?,
            version: Version::parse(version).map_err(|_| invalid())?,
        })
    }
}
