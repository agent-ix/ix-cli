// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Atomic organization-bound chart snapshots and refresh changes (FR-091).

use std::collections::BTreeMap;
use std::fs::{DirBuilder, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ix_marketplace::MetadataOrigin;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{Chart, ChartPin, ChartSource, DiscoveryError, DiscoveryErrorCode, GhcrOrganization};

const TTL_SECONDS: u64 = 3_600;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const SCHEMA_VERSION: u8 = 1;

/// Governs whether discovery can read GHCR and acquire a registry credential.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryMode {
    /// Read a fresh snapshot or fetch replacement metadata.
    CacheFirst,
    /// Force a new fetch and retain the changes from the prior snapshot.
    Refresh,
    /// Read an existing snapshot without calling the source or credential port.
    Offline,
}

/// Discovery rows and their metadata provenance.
#[derive(Debug)]
pub struct ChartDiscovery {
    /// Charts in qualified repository order.
    pub charts: Vec<Chart>,
    /// Whether this command fetched or reused metadata.
    pub origin: MetadataOrigin,
    /// Age of the returned snapshot in seconds.
    pub age_seconds: u64,
    /// Changes reported on a forced refresh.
    pub changes: Vec<ChartChange>,
}

/// A newly discovered chart or a changed tag or manifest digest.
#[derive(Debug, Eq, PartialEq)]
pub struct ChartChange {
    /// New chart metadata.
    pub current: Chart,
    /// Previous exact revision, or no value for a newly discovered identity.
    pub previous: Option<ChartPin>,
}

/// Native chart cache under the host-selected cache directory.
pub struct ChartCache(PathBuf);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    schema_version: u8,
    organization: GhcrOrganization,
    fetched_at: u64,
    charts: Vec<Chart>,
}

impl ChartCache {
    /// Selects a cache directory without accessing it.
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self(directory.into())
    }

    /// Returns discovered chart metadata with the requested fetch policy.
    ///
    /// `now` is the invocation's Unix epoch time in seconds.
    ///
    /// # Errors
    /// Returns a cache, source or credential diagnostic for the requested policy.
    #[implements("FR-091-AC-3", "FR-091-AC-4")]
    pub fn load(
        &self,
        source: &impl ChartSource,
        organization: &GhcrOrganization,
        mode: DiscoveryMode,
        now: u64,
    ) -> Result<ChartDiscovery, DiscoveryError> {
        let prior = self.read(organization, now);
        if mode == DiscoveryMode::Offline {
            return prior?.map_or_else(
                || {
                    Err(DiscoveryError::new(
                        DiscoveryErrorCode::OfflineCacheMiss,
                        "no offline metadata for the selected GHCR organization",
                    ))
                },
                |snapshot| Ok(snapshot.cached(now)),
            );
        }
        let prior = match prior.unwrap_or_default() {
            Some(snapshot)
                if mode == DiscoveryMode::CacheFirst && now - snapshot.fetched_at < TTL_SECONDS =>
            {
                return Ok(snapshot.cached(now));
            }
            prior => prior,
        };
        let mut charts = source.discover(organization)?;
        charts.sort_unstable_by(|left, right| left.pin.repository.cmp(&right.pin.repository));
        let snapshot = Snapshot {
            schema_version: SCHEMA_VERSION,
            organization: organization.clone(),
            fetched_at: now,
            charts,
        };
        if !snapshot.valid_for(organization, now) {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::InvalidMetadata,
                "discovery contains repeated or mismatched GHCR repositories",
            ));
        }
        let changes = if mode == DiscoveryMode::Refresh {
            let prior = prior
                .as_ref()
                .map_or(&[][..], |snapshot| snapshot.charts.as_slice());
            chart_changes(prior, &snapshot.charts)
        } else {
            Vec::new()
        };
        self.publish(&snapshot)?;
        Ok(ChartDiscovery {
            charts: snapshot.charts,
            origin: MetadataOrigin::Fetched,
            age_seconds: 0,
            changes,
        })
    }

    fn path(&self, organization: &GhcrOrganization) -> PathBuf {
        self.0.join(format!("{organization}.json"))
    }

    fn read(
        &self,
        organization: &GhcrOrganization,
        now: u64,
    ) -> Result<Option<Snapshot>, DiscoveryError> {
        let file = match open_regular(&self.path(organization)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(cache_invalid()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| cache_invalid())?;
        if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_BYTES) {
            return Err(cache_invalid());
        }
        let snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(|_| cache_invalid())?;
        if !snapshot.valid_for(organization, now) {
            return Err(cache_invalid());
        }
        Ok(Some(snapshot))
    }

    fn publish(&self, snapshot: &Snapshot) -> Result<(), DiscoveryError> {
        let encoded = serde_json::to_vec(snapshot).map_err(|_| cache_write())?;
        if u64::try_from(encoded.len()).is_ok_and(|len| len > MAX_BYTES) {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::DiscoveryLimit,
                "chart snapshot exceeds the cache size limit",
            ));
        }
        create_private_dir(&self.0)?;
        let mut file = NamedTempFile::new_in(&self.0).map_err(|_| cache_write())?;
        file.write_all(&encoded).map_err(|_| cache_write())?;
        file.as_file().sync_all().map_err(|_| cache_write())?;
        file.persist(self.path(&snapshot.organization))
            .map_err(|_| cache_write())?;
        Ok(())
    }
}

impl Snapshot {
    fn valid_for(&self, organization: &GhcrOrganization, now: u64) -> bool {
        self.schema_version == SCHEMA_VERSION
            && self.organization == *organization
            && self.fetched_at <= now
            && self
                .charts
                .iter()
                .all(|chart| chart.pin.organization == *organization)
            && self
                .charts
                .iter()
                .zip(self.charts.iter().skip(1))
                .all(|(left, right)| left.pin.repository < right.pin.repository)
    }

    fn cached(self, now: u64) -> ChartDiscovery {
        ChartDiscovery {
            charts: self.charts,
            origin: MetadataOrigin::Cached,
            age_seconds: now - self.fetched_at,
            changes: Vec::new(),
        }
    }
}

/// Computes newly discovered or changed chart pins by full repository identity.
#[must_use]
#[implements("FR-091-AC-4")]
pub fn chart_changes(prior: &[Chart], fresh: &[Chart]) -> Vec<ChartChange> {
    let prior: BTreeMap<_, _> = prior
        .iter()
        .map(|chart| ((&chart.pin.organization, &chart.pin.repository), &chart.pin))
        .collect();
    let mut changes = Vec::new();
    for current in fresh {
        let previous = prior
            .get(&(&current.pin.organization, &current.pin.repository))
            .copied();
        if previous != Some(&current.pin) {
            changes.push(ChartChange {
                current: current.clone(),
                previous: previous.cloned(),
            });
        }
    }
    changes.sort_unstable_by(|left, right| {
        (&left.current.pin.organization, &left.current.pin.repository).cmp(&(
            &right.current.pin.organization,
            &right.current.pin.repository,
        ))
    });
    changes
}

/// Create each missing directory with owner-only access under any umask.
///
/// The IX root above it also holds the credential stores, which refuse a root that
/// others can write.
#[implements("FR-091-AC-5")]
pub(crate) fn create_private_dir(path: &Path) -> Result<(), DiscoveryError> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;

        builder.mode(0o700);
    }
    builder.create(path).map_err(|_| cache_write())
}

pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        let descriptor = open(
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        File::from(descriptor)
    };
    #[cfg(not(unix))]
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "chart cache requires a regular file",
        ));
    }
    Ok(file)
}

pub(crate) fn cache_invalid() -> DiscoveryError {
    DiscoveryError::new(DiscoveryErrorCode::InvalidCache, "invalid chart cache")
}

pub(crate) fn cache_write() -> DiscoveryError {
    DiscoveryError::new(
        DiscoveryErrorCode::CacheWrite,
        "could not publish chart cache",
    )
}
