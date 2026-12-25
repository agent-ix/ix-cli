// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Projection of the shared plugin and module source list onto the catalog index (FR-184).
//!
//! The list also feeds the agent plugin catalogs, so their keys are ignored here.

use std::path::Path;

use ix_trace_rs::implements;
use semver::Version;
use serde::Deserialize;

use crate::index::{index_invalid, index_too_large};
use crate::storage::{open_regular, read_bounded};
use crate::{
    CatalogEntry, CatalogError, CatalogErrorCode, CatalogIndex, CatalogRelease, MAX_INDEX_BYTES,
    ModuleName, PublisherId,
};

#[derive(Deserialize)]
struct SourceList {
    plugins: Vec<SourceEntry>,
    /// Modules that are not agent plugins, such as bundles.
    #[serde(default)]
    modules: Vec<SourceEntry>,
}

#[derive(Deserialize)]
struct SourceEntry {
    group: String,
    description: String,
    #[serde(default)]
    ix: Option<IxModule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IxModule {
    module: ModuleName,
    #[serde(default)]
    published: Option<Published>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Published {
    version: Version,
    release: CatalogRelease,
}

impl CatalogIndex {
    /// Builds a publisher's index from the published entries of its source list.
    ///
    /// # Errors
    /// Returns `catalog_index_too_large` or `catalog_index_invalid` for the list or its projection.
    #[implements("FR-184-AC-2")]
    pub fn from_source_list(publisher: PublisherId, bytes: &[u8]) -> Result<Self, CatalogError> {
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(index_too_large());
        }
        let list: SourceList = serde_json::from_slice(bytes).map_err(|error| {
            let location = format!("line {} column {}", error.line(), error.column());
            index_invalid("invalid marketplace source list").with_context("location", location)
        })?;
        let entries = list
            .plugins
            .into_iter()
            .chain(list.modules)
            .filter_map(|entry| {
                let IxModule { module, published } = entry.ix?;
                let Published { version, release } = published?;
                let mut kinds: Vec<_> = release
                    .contributions
                    .iter()
                    .map(|declaration| declaration.key.kind)
                    .collect();
                kinds.sort_unstable();
                kinds.dedup();
                Some(
                    CatalogEntry::new(module, version, kinds)
                        .with_listing(entry.group, entry.description)
                        .with_release(release),
                )
            })
            .collect();
        Self::try_new(publisher, entries)
    }

    /// Reads a bounded source list from a local regular file and projects it.
    ///
    /// # Errors
    /// Returns a catalog read or validation error.
    pub fn read_source_list(publisher: PublisherId, path: &Path) -> Result<Self, CatalogError> {
        let file = open_regular(path).map_err(|error| {
            CatalogError::new(
                CatalogErrorCode::FetchFailed,
                "could not open the source list",
            )
            .with_context("io", error.kind().to_string())
        })?;
        Self::from_source_list(publisher, &read_bounded(file, MAX_INDEX_BYTES)?)
    }
}
