// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The distribution-supplied official catalog registration (FR-186).

use ix_trace_rs::implements;

use crate::{
    CatalogError, CatalogSource, CatalogSourceId, HttpsEndpoint, PublisherId, SourceLocation,
};

/// Source ID reserved for the official registration.
pub const OFFICIAL_SOURCE_ID: &str = "official";
/// Publisher the official index must assert.
pub const OFFICIAL_PUBLISHER: &str = "agent-ix";
/// Location of the official index, generated into the public `agent-plugins` repository.
pub const OFFICIAL_INDEX_URL: &str =
    "https://raw.githubusercontent.com/agent-ix/agent-plugins/HEAD/ix-index.json";

impl CatalogSource {
    /// Returns the registration the IX distribution supplies to discovery.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` if a compiled-in value violates the source grammar.
    #[implements("FR-186-AC-1")]
    pub fn official() -> Result<Self, CatalogError> {
        Ok(Self::new(
            CatalogSourceId::try_new(OFFICIAL_SOURCE_ID)?,
            PublisherId::try_new(OFFICIAL_PUBLISHER)?,
            SourceLocation::Official {
                endpoint: HttpsEndpoint::try_new(OFFICIAL_INDEX_URL)?,
            },
        ))
    }
}
