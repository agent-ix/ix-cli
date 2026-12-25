// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local deployable discovery and marketplace handoff (FR-091 and FR-092).

#![forbid(unsafe_code)]

mod cache;
mod error;
mod ghcr;
mod model;
mod packages;
mod server;

pub use cache::{ChartCache, ChartChange, ChartDiscovery, DiscoveryMode, chart_changes};
pub use error::{DiscoveryError, DiscoveryErrorCode};
pub use ghcr::{
    AuthorizedCharts, ChartAnnotations, ChartArtifact, ChartSource, Ghcr, PublicChartSource,
    RegistryCredential, RegistryCredentialLookup,
};
pub use model::{
    Chart, ChartPin, ChartRepository, ChartTag, Deployable, DeployableOrigin, DeployableRole,
    DeployableSelector, DeploymentMetadata, DiscoveredDeployable, GhcrOrganization, Namespace,
    ProviderIdentity, select_discovered,
};
pub use packages::{ChartPackages, StoredChart, StoredPackage};
pub use server::{ActivatedServerProvider, ActiveServer, PinnedServer, pin_active_server};
