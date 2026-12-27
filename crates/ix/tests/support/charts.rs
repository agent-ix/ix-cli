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

/// A chart for the namespace `apps` in the repository `charts/<name>`: a service, or an app when it has tags.
pub(crate) struct Published {
    pub(crate) chart: Chart,
    manifest: Vec<u8>,
    package: Vec<u8>,
}

impl Published {
    /// Package the files below the directory of the chart.
    pub(crate) fn new(
        name: &str,
        tags: &[&str],
        files: &[(&str, &str)],
    ) -> Result<Self, Box<dyn Error>> {
        let (role, deployable) = if tags.is_empty() {
            (DeployableRole::Service, "service")
        } else {
            (DeployableRole::App, "app")
        };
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
                "org.agent-ix.tags": tags.join(","),
                "org.agent-ix.namespace": "apps",
            },
        })
        .to_string()
        .into_bytes();
        Ok(Self {
            chart: Chart {
                pin: ChartPin {
                    organization: GhcrOrganization::try_new("agent-ix")?,
                    repository: ChartRepository::try_new(&format!("charts/{name}"))?,
                    version: ChartTag::try_new("1.0.0")?,
                    digest: sha256(&manifest)?,
                },
                metadata: DeploymentMetadata {
                    role,
                    namespace: Namespace::try_new("apps")?,
                    title: None,
                    category: None,
                    tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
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
