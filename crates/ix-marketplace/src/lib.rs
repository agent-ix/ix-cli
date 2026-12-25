// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Marketplace source validation, catalog search and index publication (FR-072–FR-074).

#![forbid(unsafe_code)]

mod error;
mod fetch;
mod index;
mod registry;
mod search;
mod source;
mod storage;

pub use error::{CatalogError, CatalogErrorCode};
pub use fetch::{CatalogAuthorization, CatalogCredentialLookup, CatalogFetcher, NativeFetcher};
pub use index::{CatalogEntry, CatalogIndex, ContributionKind, INDEX_FILENAME, MAX_INDEX_BYTES};
pub use registry::CatalogSources;
pub use search::{
    CatalogRow, Marketplace, MetadataOrigin, SearchFailure, SearchMode, SearchReport, SearchRequest,
};
pub use source::{
    CatalogCredentialRef, CatalogSource, CatalogSourceId, GitRevision, HttpsEndpoint,
    LocalCatalogPath, ModuleName, PublisherId, SourceLocation,
};
pub use storage::{CatalogCache, write_index};
