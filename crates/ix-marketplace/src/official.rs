// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The distribution-supplied official catalog registration (FR-186).

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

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
/// Location of the Agent IX index that a customer signs in to. The repository is private.
pub const PRIVATE_INDEX_URL: &str =
    "https://raw.githubusercontent.com/agent-ix/private-catalog/HEAD/ix-index.json";

/// Who vouches for a module (FR-202).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleOrigin {
    /// An Agent IX module from a source that the distribution supplies.
    FirstParty,
    /// Content of a local directory that the operator selected.
    Linked,
    /// Every other module, including one that an operator source publishes as `agent-ix`.
    Community,
}

impl ModuleOrigin {
    /// Operator-facing attribution, shared by search, approval and receipts.
    #[must_use]
    #[implements("FR-202-AC-1")]
    pub fn attribution(self, review: Option<&crate::ReviewRecord>) -> String {
        let party = match self {
            Self::FirstParty => "first-party",
            Self::Community => "community",
            Self::Linked => "linked",
        };
        match review {
            Some(record) => format!(
                "{party}, reviewed by {} on {}",
                record.reviewer, record.date
            ),
            None => format!("{party}, not reviewed"),
        }
    }

    #[implements("FR-202-AC-1", "FR-202-AC-3", "FR-202-AC-4", "FR-202-AC-5")]
    pub(crate) fn classify(source: &CatalogSourceId, publisher: &str) -> Self {
        match source.as_str() {
            LINK_SOURCE_ID => Self::Linked,
            OFFICIAL_SOURCE_ID if publisher == OFFICIAL_PUBLISHER => Self::FirstParty,
            _ => Self::Community,
        }
    }
}

impl ArtifactIdentity {
    /// Returns who vouches for this artifact. The source decides, not the publisher alone.
    #[must_use]
    #[implements("FR-201-AC-2")]
    pub fn origin(&self) -> ModuleOrigin {
        ModuleOrigin::classify(&self.source, self.module.publisher())
    }
}

impl CatalogSource {
    /// Classify a listed publisher using the distribution's exact private endpoint set.
    #[must_use]
    #[implements("FR-202-AC-3", "FR-202-AC-4", "FR-202-AC-5")]
    pub fn module_origin(
        &self,
        publisher: &str,
        private_endpoints: &[HttpsEndpoint],
    ) -> ModuleOrigin {
        if publisher != OFFICIAL_PUBLISHER || self.publisher().as_str() != OFFICIAL_PUBLISHER {
            return ModuleOrigin::Community;
        }
        match self.location() {
            SourceLocation::Official { endpoint }
                if self.id().as_str() == OFFICIAL_SOURCE_ID
                    && endpoint.as_str() == OFFICIAL_INDEX_URL =>
            {
                ModuleOrigin::FirstParty
            }
            SourceLocation::Private { endpoint, .. } if private_endpoints.contains(endpoint) => {
                ModuleOrigin::FirstParty
            }
            _ => ModuleOrigin::Community,
        }
    }

    /// Returns the private index endpoints that the IX distribution names as its own.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` if a compiled-in value violates the source grammar.
    #[implements("FR-202-AC-6")]
    pub fn private_endpoints() -> Result<Vec<HttpsEndpoint>, CatalogError> {
        Ok(vec![HttpsEndpoint::try_new(PRIVATE_INDEX_URL)?])
    }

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
