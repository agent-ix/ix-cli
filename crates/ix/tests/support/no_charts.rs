// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! A chart cache of a registry without charts, so that init finds no default release.

use std::error::Error;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ix_discovery::{
    Chart, ChartCache, ChartSource, DiscoveryError, DiscoveryMode, GhcrOrganization,
};

struct NoCharts;

impl ChartSource for NoCharts {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Ok(Vec::new())
    }
}

/// Record the discovery below the cache directory of the host.
pub(crate) fn store(cache: &Path) -> Result<(), Box<dyn Error>> {
    ChartCache::new(cache.join("deployments/metadata")).load(
        &NoCharts,
        &GhcrOrganization::try_new("agent-ix")?,
        DiscoveryMode::CacheFirst,
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?;
    Ok(())
}
