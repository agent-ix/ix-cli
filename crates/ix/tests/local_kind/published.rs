// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Published charts, put in the host cache as a discovery and a download would.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ix_discovery::{
    Chart, ChartArtifact, ChartCache, ChartPackages, ChartPin, ChartRepository, ChartSource,
    ChartTag, DeployableRole, DeploymentMetadata, DiscoveryError, DiscoveryErrorCode,
    DiscoveryMode, GhcrOrganization, Namespace, PublicChartSource,
};
use ix_marketplace::ArtifactDigest;
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::Test;

const VERSION: &str = "1.0.0";

fn digest(bytes: &[u8]) -> Test<ArtifactDigest> {
    Ok(ArtifactDigest::try_new(&format!(
        "sha256:{}",
        hex::encode(Sha256::digest(bytes))
    ))?)
}

pub(super) struct Package {
    chart: Chart,
    manifest: Vec<u8>,
    archive: Vec<u8>,
}

impl Package {
    /// Package the files of one chart with one tag. An umbrella names its entry chart.
    pub(super) fn new(
        repository: &str,
        namespace: &str,
        entry: Option<&str>,
        tag: &str,
        files: &[(&str, &str)],
    ) -> Test<Self> {
        let repository = ChartRepository::try_new(repository)?;
        let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(compressed);
        for (file, text) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len().try_into()?);
            header.set_mode(0o600);
            let path = format!("{}/{file}", repository.name());
            archive.append_data(&mut header, path, text.as_bytes())?;
        }
        let archive = archive.into_inner()?.finish()?;
        let role = if entry.is_some() { "app" } else { "service" };
        let mut annotations = json!({
            "org.agent-ix.deployable": role,
            "org.agent-ix.namespace": namespace,
            "org.agent-ix.tags": tag,
            // Helm records these two for every pushed chart.
            "org.opencontainers.image.title": repository.name(),
            "org.opencontainers.image.version": VERSION,
        });
        if let (Some(entry), Some(fields)) = (entry, annotations.as_object_mut()) {
            fields.insert("org.agent-ix.entry".to_owned(), json!(entry));
        }
        let manifest = json!({
            "schemaVersion": 2,
            "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
            "layers": [{
                "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
                "digest": digest(&archive)?.as_str(),
                "size": archive.len(),
            }],
            "annotations": annotations,
        })
        .to_string()
        .into_bytes();
        Ok(Self {
            chart: Chart {
                pin: ChartPin {
                    organization: GhcrOrganization::try_new("agent-ix")?,
                    repository,
                    version: ChartTag::try_new(VERSION)?,
                    digest: digest(&manifest)?,
                },
                metadata: DeploymentMetadata {
                    role: if entry.is_some() {
                        DeployableRole::App
                    } else {
                        DeployableRole::Service
                    },
                    namespace: Namespace::try_new(namespace)?,
                    title: None,
                    category: None,
                    tags: vec![tag.to_owned()],
                    source: None,
                    entry: entry.map(str::to_owned),
                },
            },
            manifest,
            archive,
        })
    }

    pub(super) fn digest(&self) -> &str {
        self.chart.pin.digest.as_str()
    }

    pub(super) fn archive(&self) -> &[u8] {
        &self.archive
    }
}

/// Every chart of the organization.
pub(super) struct Organization(pub(super) Vec<Package>);

impl Organization {
    /// Store the packages and their metadata below the cache directory of `ix`.
    pub(super) fn cache(&self, cache: &Path) -> Test {
        let cache = cache.join("deployments");
        let packages = ChartPackages::new(cache.join("charts"));
        for package in &self.0 {
            packages.package(Some(self), package.chart.pin.clone())?;
        }
        ChartCache::new(cache.join("metadata")).load(
            self,
            &GhcrOrganization::try_new("agent-ix")?,
            DiscoveryMode::Refresh,
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        )?;
        Ok(())
    }

    fn find(&self, matches: impl Fn(&ChartPin) -> bool) -> Result<&Package, DiscoveryError> {
        self.0
            .iter()
            .find(|package| matches(&package.chart.pin))
            .ok_or_else(|| {
                DiscoveryError::new(
                    DiscoveryErrorCode::Missing,
                    "The fixture has no such chart.",
                )
            })
    }
}

impl ChartSource for Organization {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Ok(self.0.iter().map(|package| package.chart.clone()).collect())
    }
}

impl PublicChartSource for Organization {
    fn public_chart(
        &self,
        _: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        self.find(|pin| pin.repository == *repository)
            .map(|package| package.chart.clone())
    }

    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        let package = self.find(|known| known == pin)?;
        ChartArtifact::verify(pin, package.manifest.clone(), package.archive.clone())
    }
}
