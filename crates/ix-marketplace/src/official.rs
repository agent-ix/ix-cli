// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The distribution-supplied official catalog registration (FR-186).

use ix_trace_rs::implements;

use crate::{
    ArtifactIdentity, CatalogError, CatalogSource, CatalogSourceId, HttpsEndpoint, PublisherId,
    SourceLocation,
};

/// Source ID reserved for the official registration.
pub const OFFICIAL_SOURCE_ID: &str = "official";
/// Source ID recorded for linked content, which no catalog supplies.
pub(crate) const LINK_SOURCE_ID: &str = "local-link";
/// Publisher the official index must assert.
pub const OFFICIAL_PUBLISHER: &str = "agent-ix";
/// Location of the official index, generated into the public `agent-plugins` repository.
pub const OFFICIAL_INDEX_URL: &str =
    "https://raw.githubusercontent.com/agent-ix/agent-plugins/HEAD/ix-index.json";

/// Who vouches for a module (FR-202).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModuleOrigin {
    /// An Agent IX module from a source that the distribution supplies.
    FirstParty,
    /// Content of a local directory that the operator selected.
    Linked,
    /// Every other module, including one that an operator source publishes as `agent-ix`.
    Community,
}

impl ArtifactIdentity {
    /// Returns who vouches for this artifact. The source decides, not the publisher alone.
    #[must_use]
    #[implements("FR-201-AC-2")]
    pub fn origin(&self) -> ModuleOrigin {
        match self.source.as_str() {
            LINK_SOURCE_ID => ModuleOrigin::Linked,
            OFFICIAL_SOURCE_ID if self.module.publisher() == OFFICIAL_PUBLISHER => {
                ModuleOrigin::FirstParty
            }
            _ => ModuleOrigin::Community,
        }
    }
}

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
