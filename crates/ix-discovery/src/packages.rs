// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local store of digest-verified OCI chart bytes (FR-107).

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use ix_marketplace::ArtifactDigest;
use ix_trace_rs::implements;
use tempfile::NamedTempFile;

use crate::cache::{cache_invalid, cache_write, create_private_dir, open_regular};
use crate::ghcr::digest_of;
use crate::{
    Chart, ChartArtifact, ChartPin, ChartRepository, DeploymentMetadata, DiscoveryError,
    DiscoveryErrorCode, GhcrOrganization, PublicChartSource,
};

const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MANIFEST: &str = "manifest.json";
const PACKAGE: &str = "chart.tgz";

/// One selected chart whose stored bytes matched its pin when it was returned.
#[derive(Debug)]
pub struct StoredChart {
    /// Exact registry selection and the metadata from its verified manifest.
    pub chart: Chart,
    /// Stored OCI manifest.
    pub manifest: PathBuf,
    /// Stored Helm content layer.
    pub package: PathBuf,
}

/// One stored package whose bytes match the digest that it was stored under.
#[derive(Debug)]
pub struct StoredPackage {
    /// Deployment metadata from the verified manifest.
    pub metadata: DeploymentMetadata,
    /// Stored Helm content layer.
    pub package: PathBuf,
}

/// Verified chart packages under the host-selected cache directory.
///
/// Every operation takes the public source only when remote reads are permitted.
pub struct ChartPackages(PathBuf);

impl ChartPackages {
    /// Selects a store directory without accessing it.
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self(directory.into())
    }

    /// Select one explicit public repository and record its resolved pin.
    ///
    /// Without a source, this uses the pin and bytes recorded by an earlier selection.
    ///
    /// # Errors
    /// Returns an offline cache miss, a registry access refusal or an integrity diagnostic.
    #[implements("FR-107-AC-2", "FR-114-AC-1", "FR-114-AC-2")]
    pub fn select(
        &self,
        source: Option<&dyn PublicChartSource>,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<StoredChart, DiscoveryError> {
        let record = self.record(organization, repository)?;
        let Some(remote) = source else {
            let bytes = read(&record)?.ok_or_else(cache_miss)?;
            let pin: ChartPin = serde_json::from_slice(&bytes).map_err(|_| cache_invalid())?;
            if pin.organization != *organization || pin.repository != *repository {
                return Err(cache_invalid());
            }
            return self.package(None, pin);
        };
        let selected = remote.public_chart(organization, repository)?;
        let stored = self.package(source, selected.pin)?;
        let encoded = serde_json::to_vec(&stored.chart.pin).map_err(|_| cache_write())?;
        publish(&record, &encoded)?;
        Ok(stored)
    }

    /// Return the exact pinned bytes from the store or the permitted public source.
    ///
    /// # Errors
    /// Returns an offline cache miss, a registry access refusal or an integrity diagnostic.
    #[implements("FR-107-AC-2", "FR-114-AC-1", "FR-114-AC-2")]
    pub fn package(
        &self,
        source: Option<&dyn PublicChartSource>,
        pin: ChartPin,
    ) -> Result<StoredChart, DiscoveryError> {
        let directory = self.0.join("blobs").join(hex(&pin.digest));
        let manifest = directory.join(MANIFEST);
        let package = directory.join(PACKAGE);
        let stored = match (read(&manifest), read(&package)) {
            (Ok(Some(manifest)), Ok(Some(package))) => {
                ChartArtifact::verify(&pin, manifest, package).map_err(|_| cache_invalid())
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
            _ => Err(cache_miss()),
        };
        let artifact = match (stored, source) {
            (Ok(artifact), _) => artifact,
            (Err(error), None) => return Err(error),
            (Err(_), Some(source)) => {
                let artifact = source.public_artifact(&pin)?;
                publish(&package, artifact.package())?;
                publish(&manifest, artifact.manifest())?;
                artifact
            }
        };
        Ok(StoredChart {
            chart: Chart {
                metadata: artifact.metadata()?,
                pin,
            },
            manifest,
            package,
        })
    }

    /// Every stored package that Helm published as `<name>-<version>`, without a remote read.
    ///
    /// Packages with the same name and version but different digests are all returned.
    ///
    /// # Errors
    /// Returns a cache diagnostic for an unreadable store and for bytes that do not match their
    /// digest.
    #[implements("FR-182-AC-4")]
    pub fn named(&self, chart: &str) -> Result<Vec<StoredPackage>, DiscoveryError> {
        let entries = match std::fs::read_dir(self.0.join("blobs")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(cache_invalid()),
        };
        let mut found = Vec::new();
        for entry in entries {
            let directory = entry.map_err(|_| cache_invalid())?.path();
            let Some(manifest) = read(&directory.join(MANIFEST))? else {
                continue;
            };
            if ChartArtifact::label(&manifest).as_deref() != Some(chart) {
                continue;
            }
            let package = directory.join(PACKAGE);
            let digest = directory
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| ArtifactDigest::try_new(&format!("sha256:{name}")).ok())
                .ok_or_else(cache_invalid)?;
            let bytes = read(&package)?.ok_or_else(cache_invalid)?;
            let artifact = ChartArtifact::verify_digest(&digest, manifest, bytes)
                .map_err(|_| cache_invalid())?;
            found.push(StoredPackage {
                metadata: artifact.metadata()?,
                package,
            });
        }
        Ok(found)
    }

    fn record(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<PathBuf, DiscoveryError> {
        let name = digest_of(format!("{organization}/{repository}").as_bytes())?;
        Ok(self.0.join("selected").join(format!("{}.json", hex(&name))))
    }
}

fn hex(digest: &ArtifactDigest) -> &str {
    digest
        .as_str()
        .strip_prefix("sha256:")
        .unwrap_or(digest.as_str())
}

fn cache_miss() -> DiscoveryError {
    DiscoveryError::new(
        DiscoveryErrorCode::OfflineCacheMiss,
        "the selected chart has no verified local package",
    )
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, DiscoveryError> {
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(cache_invalid()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| cache_invalid())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(cache_invalid());
    }
    Ok(Some(bytes))
}

fn publish(path: &Path, bytes: &[u8]) -> Result<(), DiscoveryError> {
    let directory = path.parent().ok_or_else(cache_write)?;
    create_private_dir(directory)?;
    let mut file = NamedTempFile::new_in(directory).map_err(|_| cache_write())?;
    file.write_all(bytes).map_err(|_| cache_write())?;
    file.as_file().sync_all().map_err(|_| cache_write())?;
    file.persist(path).map_err(|_| cache_write())?;
    Ok(())
}
