// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Small published charts and routing profile files.

#![allow(dead_code, reason = "each test crate uses its own part of the fixture")]

use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use ix_discovery::{
    Chart, ChartArtifact, ChartPackages, ChartPin, ChartRepository, DiscoveryError,
    GhcrOrganization, PublicChartSource, StoredChart,
};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// One published chart, which also serves as its own registry.
pub(crate) struct Published {
    pub(crate) pin: ChartPin,
    manifest: Vec<u8>,
    archive: Vec<u8>,
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(digest(&SHA256, bytes)))
}

impl Published {
    /// A chart of the given role, `service` or `app`, with an optional umbrella entry.
    pub(crate) fn new(name: &str, version: &str, role: &str, entry: Option<&str>) -> Result<Self> {
        Self::declaring(name, version, (name, version), role, entry)
    }

    /// A chart whose archive declares another name or version than its registry entry.
    pub(crate) fn declaring(
        name: &str,
        version: &str,
        declared: (&str, &str),
        role: &str,
        entry: Option<&str>,
    ) -> Result<Self> {
        let archive = archive(declared.0, declared.1, role)?;
        Self::packaged(name, version, role, entry, archive)
    }

    /// Wrap a local Helm archive in the fixture registry's pinned manifest.
    pub(crate) fn packaged(
        name: &str,
        version: &str,
        role: &str,
        entry: Option<&str>,
        archive: Vec<u8>,
    ) -> Result<Self> {
        let mut manifest = json!({
            "schemaVersion": 2,
            "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
            "layers": [{
                "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
                "digest": sha256(&archive),
                "size": archive.len(),
            }],
            "annotations": {
                "org.opencontainers.image.title": name,
                "org.opencontainers.image.version": version,
                "org.agent-ix.deployable": role,
            },
        });
        if let (Some(entry), Some(annotations)) = (
            entry,
            manifest
                .get_mut("annotations")
                .and_then(Value::as_object_mut),
        ) {
            annotations.insert("org.agent-ix.entry".to_owned(), json!(entry));
        }
        let manifest = manifest.to_string().into_bytes();
        Ok(Self {
            pin: serde_json::from_value(json!({
                "organization": "example-org",
                "repository": format!("charts/{name}"),
                "version": version,
                "digest": sha256(&manifest),
            }))?,
            manifest,
            archive,
        })
    }

    /// Acquire the chart into the store, as a deployment does.
    pub(crate) fn save(&self, store: &ChartPackages) -> Result<StoredChart> {
        Ok(store.package(Some(self), self.pin.clone())?)
    }
}

impl PublicChartSource for Published {
    fn public_chart(
        &self,
        _organization: &GhcrOrganization,
        _repository: &ChartRepository,
    ) -> std::result::Result<Chart, DiscoveryError> {
        Ok(Chart {
            pin: self.pin.clone(),
            metadata: self.public_artifact(&self.pin)?.metadata()?,
        })
    }

    fn public_artifact(
        &self,
        pin: &ChartPin,
    ) -> std::result::Result<ChartArtifact, DiscoveryError> {
        ChartArtifact::verify(pin, self.manifest.clone(), self.archive.clone())
    }
}

/// A packaged chart that holds only its own metadata. The description varies its bytes.
fn archive(name: &str, version: &str, description: &str) -> io::Result<Vec<u8>> {
    let text =
        format!("apiVersion: v2\nname: {name}\nversion: {version}\ndescription: {description}\n");
    let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(compressed);
    let mut header = tar::Header::new_gnu();
    header.set_size(text.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    archive.append_data(&mut header, format!("{name}/Chart.yaml"), text.as_bytes())?;
    archive.into_inner()?.finish()
}

/// Profile text that approves the connector and the given `host cluster namespace release entry`
/// rows. An entry of `-` stands for none.
pub(crate) fn profile(pin: &ChartPin, routes: &[&str]) -> Result<String> {
    let routes: Vec<_> = routes
        .iter()
        .map(|route| {
            let mut parts = route.split_whitespace();
            let mut row = serde_json::Map::new();
            for field in ["host", "cluster", "namespace", "release", "entry"] {
                match parts.next() {
                    Some("-") | None => {}
                    Some(value) => {
                        row.insert(field.to_owned(), json!(value));
                    }
                }
            }
            Value::Object(row)
        })
        .collect();
    Ok(serde_json::to_string_pretty(&json!({
        "version": 1,
        "connector": pin,
        "edge": {"hosts": "exact", "host_header": "unchanged"},
        "routes": routes,
    }))?)
}

/// Place a profile with the given mode below an IX user root and return its path.
pub(crate) fn approve(user_root: &Path, text: &str, mode: u32) -> io::Result<PathBuf> {
    let directory = user_root.join("tunnel");
    std::fs::create_dir_all(&directory)?;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    let path = directory.join("routing-profile.yaml");
    std::fs::write(&path, text)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    Ok(path)
}
