// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Operator-owned source registrations stored separately from catalog snapshots (FR-072).

use std::fs::{File, OpenOptions};
use std::io;
use std::path::PathBuf;

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::index::encode;
use crate::official::LINK_SOURCE_ID;
use crate::storage::{create_private_dir, open_regular, publish_bytes, read_bounded, write_failed};
use crate::{
    CatalogError, CatalogErrorCode, CatalogSource, CatalogSourceId, OFFICIAL_SOURCE_ID,
    SourceLocation,
};

const REGISTRY_FILENAME: &str = "sources.json";
pub(crate) const REGISTRY_VERSION: u8 = 1;
const MAX_REGISTRY_BYTES: usize = 1024 * 1024;

/// Versioned source registry below the operator's selected user configuration root.
#[derive(Clone, Debug)]
pub struct CatalogSources(PathBuf);

impl CatalogSources {
    /// Selects the registry directory. The first add creates it.
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self(directory.into())
    }

    /// Reads the selected source registrations in source-ID order.
    ///
    /// # Errors
    /// Returns `catalog_registry_invalid` if the existing registry cannot be read or validated.
    #[implements("FR-072-AC-4")]
    pub fn list(&self) -> Result<Vec<CatalogSource>, CatalogError> {
        self.read().map(|registry| registry.sources)
    }

    /// Registers a verified locator and publisher binding for future discovery.
    ///
    /// # Errors
    /// Returns a typed registry, write or duplicate-source error.
    #[implements("FR-072-AC-4")]
    pub fn add(&self, source: CatalogSource) -> Result<(), CatalogError> {
        let _publication = crate::lifecycle::window::catalog_publication(&self.0)
            .map_err(|error| crate::storage::catalog_publication_failure(&error))?;
        if reserved(&source) {
            return Err(CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "the source ID or kind is reserved for the distribution",
            )
            .with_context("source", source.id().as_str()));
        }
        create_private_dir(&self.0)?;
        let _lock = self.lock()?;
        let mut registry = self.read()?;
        let search = registry
            .sources
            .binary_search_by(|candidate| candidate.id().cmp(source.id()));
        let Err(position) = search else {
            return Err(CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "duplicate catalog source ID",
            )
            .with_context("source", source.id().as_str()));
        };
        registry.sources.insert(position, source);
        self.publish(&registry)
    }

    /// Removes a previously registered source from future discovery.
    ///
    /// # Errors
    /// Returns a typed registry, write or unknown-source error.
    #[implements("FR-072-AC-4")]
    pub fn remove(&self, id: &CatalogSourceId) -> Result<(), CatalogError> {
        let _publication = crate::lifecycle::window::catalog_publication(&self.0)
            .map_err(|error| crate::storage::catalog_publication_failure(&error))?;
        if !self.0.try_exists().map_err(|error| write_failed(&error))? {
            return Err(unknown_source(id));
        }
        let _lock = self.lock()?;
        let mut registry = self.read()?;
        let position = registry
            .sources
            .binary_search_by(|source| source.id().cmp(id))
            .map_err(|_| unknown_source(id))?;
        registry.sources.remove(position);
        self.publish(&registry)
    }

    pub(crate) fn lock(&self) -> Result<File, CatalogError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.0.join("sources.lock"))
            .map_err(|error| write_failed(&error))?;
        file.lock().map_err(|error| write_failed(&error))?;
        Ok(file)
    }

    fn read(&self) -> Result<Registry, CatalogError> {
        let file = match open_regular(&self.0.join(REGISTRY_FILENAME)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Registry::default()),
            Err(error) => {
                return Err(invalid_registry().with_context("io", error.kind().to_string()));
            }
        };
        let bytes = read_bounded(file, MAX_REGISTRY_BYTES).map_err(|_| invalid_registry())?;
        let mut registry: Registry =
            serde_json::from_slice(&bytes).map_err(|_| invalid_registry())?;
        registry
            .sources
            .sort_unstable_by(|left, right| left.id().cmp(right.id()));
        if registry.version != REGISTRY_VERSION
            || registry.sources.iter().any(reserved)
            || registry
                .sources
                .windows(2)
                .any(|pair| matches!(pair, [left, right] if left.id() == right.id()))
        {
            return Err(invalid_registry());
        }
        Ok(registry)
    }

    fn publish(&self, registry: &Registry) -> Result<(), CatalogError> {
        let bytes = encode(registry, MAX_REGISTRY_BYTES)?;
        publish_bytes(&self.0, &self.0.join(REGISTRY_FILENAME), &bytes)
    }
}

/// Whether only the distribution may supply this source.
#[implements("FR-186-AC-1", "FR-201-AC-2")]
fn reserved(source: &CatalogSource) -> bool {
    matches!(source.location(), SourceLocation::Official { .. })
        || [OFFICIAL_SOURCE_ID, LINK_SOURCE_ID].contains(&source.id().as_str())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u8,
    sources: Vec<CatalogSource>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            version: REGISTRY_VERSION,
            sources: Vec::new(),
        }
    }
}

fn invalid_registry() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::RegistryInvalid,
        "invalid marketplace source registry",
    )
}

fn unknown_source(id: &CatalogSourceId) -> CatalogError {
    CatalogError::new(CatalogErrorCode::SourceUnknown, "unknown catalog source")
        .with_context("source", id.as_str())
}
