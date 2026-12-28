// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Servers that the registered marketplaces advertise beside the charts (FR-092).

use std::time::{SystemTime, UNIX_EPOCH};

use ix_config::ConfigRoots;
use ix_marketplace::{
    CatalogError, ContributionOffer, ContributionSearchReport, Marketplace, NativeFetcher,
    SearchMode, SearchRequest,
};
use ix_trace_rs::implements;
use serde::Serialize;

use super::Systems;
use crate::secrets::catalog::{CatalogCredentials, catalog_cache};

/// Search every registered marketplace source for named servers.
#[implements("FR-092-AC-4", "FR-092-AC-5")]
pub(super) fn search(
    systems: &impl Systems,
    roots: &ConfigRoots,
    mode: SearchMode,
) -> Result<ContributionSearchReport, CatalogError> {
    let credentials = CatalogCredentials::new(roots);
    let fetcher = NativeFetcher::new().with_credentials(&credentials);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    Marketplace::try_new(
        systems.catalog_sources(roots)?,
        catalog_cache(roots)?,
        fetcher,
    )?
    .search_servers(SearchRequest {
        query: None,
        source: None,
        mode,
        now,
    })
}

/// One advertised server in the machine-readable catalog.
#[derive(Serialize)]
pub(super) struct ServerRow<'a> {
    name: &'a str,
    module: String,
    source: &'a str,
    version: String,
    origin: &'static str,
    age_seconds: u64,
}

impl<'a> From<&'a ContributionOffer> for ServerRow<'a> {
    fn from(offer: &'a ContributionOffer) -> Self {
        Self {
            name: &offer.contribution.name,
            module: offer.contribution.module.to_string(),
            source: offer.source.as_str(),
            version: offer.version.to_string(),
            origin: offer.origin.as_str(),
            age_seconds: offer.age_seconds,
        }
    }
}

impl ServerRow<'_> {
    /// The cells of the text catalog.
    pub(super) fn cells(&self) -> [String; 5] {
        [
            self.name.to_owned(),
            self.module.clone(),
            self.source.to_owned(),
            self.version.clone(),
            format!("{}, {}s", self.origin, self.age_seconds),
        ]
    }
}
