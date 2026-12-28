// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! One published chart, for seeding the host cache through its own store.

use std::error::Error;
use std::fmt::Write as _;

use ix_discovery::{
    Chart, ChartArtifact, ChartPin, ChartRepository, ChartSource, ChartTag, DeployableRole,
    DeploymentMetadata, DiscoveryError, GhcrOrganization, Namespace, PublicChartSource,
};
use ix_marketplace::ArtifactDigest;
use serde_json::json;

fn sha256(bytes: &[u8]) -> Result<ArtifactDigest, Box<dyn Error>> {
    let mut value = "sha256:".to_owned();
    for byte in aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref() {
        write!(value, "{byte:02x}")?;
    }
    Ok(ArtifactDigest::try_new(&value)?)
}

/// A chart in the repository `charts/<name>`.
pub(crate) struct Published {
    pub(crate) chart: Chart,
    manifest: Vec<u8>,
    package: Vec<u8>,
}

impl Published {
    /// Package a service of version 1.0.0 from the files below the directory of the chart.
    pub(crate) fn new(
        name: &str,
        namespace: &str,
        files: &[(&str, &str)],
    ) -> Result<Self, Box<dyn Error>> {
        let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(compressed);
        for (file, text) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len().try_into()?);
            header.set_mode(0o600);
            header.set_cksum();
            archive.append_data(&mut header, format!("{name}/{file}"), text.as_bytes())?;
        }
        let package = archive.into_inner()?.finish()?;
        Self::packaged(name, "1.0.0", DeployableRole::Service, namespace, package)
    }

    /// Publish a finished package.
    pub(crate) fn packaged(
        name: &str,
        version: &str,
        role: DeployableRole,
        namespace: &str,
        package: Vec<u8>,
    ) -> Result<Self, Box<dyn Error>> {
        let deployable = match role {
            DeployableRole::App => "app",
            DeployableRole::Service => "service",
        };
        let manifest = json!({
            "schemaVersion": 2,
            "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
            "layers": [{
                "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
                "digest": sha256(&package)?.as_str(),
                "size": package.len(),
            }],
            "annotations": {
                "org.agent-ix.deployable": deployable,
                "org.agent-ix.namespace": namespace,
            },
        })
        .to_string()
        .into_bytes();
        Ok(Self {
            chart: Chart {
                pin: ChartPin {
                    organization: GhcrOrganization::try_new("agent-ix")?,
                    repository: ChartRepository::try_new(&format!("charts/{name}"))?,
                    version: ChartTag::try_new(version)?,
                    digest: sha256(&manifest)?,
                },
                metadata: DeploymentMetadata {
                    role,
                    namespace: Namespace::try_new(namespace)?,
                    title: None,
                    category: None,
                    tags: vec![],
                    source: None,
                    entry: None,
                },
            },
            manifest,
            package,
        })
    }
}

impl ChartSource for Published {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Ok(vec![self.chart.clone()])
    }
}

impl PublicChartSource for Published {
    fn public_chart(
        &self,
        _: &GhcrOrganization,
        _: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        Ok(self.chart.clone())
    }

    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        ChartArtifact::verify(pin, self.manifest.clone(), self.package.clone())
    }
}
