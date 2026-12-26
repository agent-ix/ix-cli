// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Durable exposure and connector-cleanup records (FR-124, FR-126 through FR-128).

use std::collections::BTreeSet;
use std::path::Path;

use ix_cluster::ClusterIdentity;
use ix_config::OwnerFile;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::{DesiredHost, Error, ErrorCode, LegacyEntry, Projection, ReleaseKey};

/// Version of the exposure record that another `ix` version must be able to read.
pub const VERSION: u8 = 1;

/// Exact identity of one credential Secret, without its contents.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SecretIdentity {
    /// Secret name in the connector namespace.
    pub name: String,
    /// Kubernetes object identity.
    pub uid: String,
    /// Observed object version.
    pub resource_version: String,
}

/// A requested host together with the projection that serves it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intent {
    pub(crate) host: DesiredHost,
    pub(crate) projection: Projection,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Exposure {
    /// Helm and the observed routing confirmed the intent.
    Active(Intent),
    /// A change was handed to Helm, or was about to be, and is not confirmed.
    Applying {
        prior: Option<Intent>,
        proposed: Intent,
    },
    /// The owned projection is being withdrawn. `None` means that no route was found.
    Removing { projection: Option<Projection> },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) key: ReleaseKey,
    /// Shared npm entry bound to this release.
    pub(crate) legacy: Option<LegacyEntry>,
    pub(crate) exposure: Exposure,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectorCleanup {
    pub(crate) cluster: ClusterIdentity,
    pub(crate) secret: SecretIdentity,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    version: u8,
    pub(crate) exposures: Vec<Record>,
    pub(crate) cleanups: Vec<ConnectorCleanup>,
}

impl Document {
    pub(crate) fn record(&self, key: &ReleaseKey) -> Option<&Record> {
        self.exposures.iter().find(|record| record.key == *key)
    }

    /// Records of the same release on instances that the key's cluster replaced.
    pub(crate) fn replaced<'d>(&'d self, key: &'d ReleaseKey) -> impl Iterator<Item = &'d Record> {
        self.exposures
            .iter()
            .filter(|record| key.supersedes(&record.key))
    }

    pub(crate) fn cleanup(&self, cluster: &ClusterIdentity) -> Option<&SecretIdentity> {
        self.cleanups
            .iter()
            .find(|cleanup| cleanup.cluster == *cluster)
            .map(|cleanup| &cleanup.secret)
    }
}

/// Owner-only tunnel state under the selected IX user root.
pub struct StateStore(OwnerFile);

impl StateStore {
    /// Select the state of an IX user root. Nothing is read or created.
    #[must_use]
    pub fn new(user_root: &Path) -> Self {
        Self(OwnerFile::new(user_root.join("tunnel").join("state.json")))
    }

    /// Read the validated document without changing it.
    #[implements("FR-126-AC-3")]
    pub(crate) fn load(&self) -> Result<Document, Error> {
        decode(self.0.read()?)
    }

    fn update(&self, change: impl FnOnce(&mut Document)) -> Result<(), Error> {
        self.0.update(|current| {
            let mut document = decode(current)?;
            change(&mut document);
            serde_json::to_vec_pretty(&document).map_err(|_| malformed())
        })
    }

    #[implements("FR-126-AC-1", "FR-127-AC-3")]
    pub(crate) fn put(&self, record: Record) -> Result<(), Error> {
        self.update(|document| {
            document.exposures.retain(|other| other.key != record.key);
            document.exposures.push(record);
            document.exposures.sort_by(|a, b| a.key.cmp(&b.key));
        })
    }

    /// Delete the record of a release and those of the instances that its cluster replaced.
    #[implements("FR-126-AC-4")]
    pub(crate) fn remove(&self, key: &ReleaseKey) -> Result<(), Error> {
        self.update(|document| {
            document
                .exposures
                .retain(|record| record.key != *key && !key.supersedes(&record.key));
        })
    }

    /// Record or clear the credential that a removed connector leaves behind.
    #[implements("FR-124-AC-2", "FR-124-AC-3")]
    pub(crate) fn set_cleanup(
        &self,
        cluster: &ClusterIdentity,
        secret: Option<SecretIdentity>,
    ) -> Result<(), Error> {
        self.update(|document| {
            document
                .cleanups
                .retain(|cleanup| cleanup.cluster != *cluster);
            document
                .cleanups
                .extend(secret.map(|secret| ConnectorCleanup {
                    cluster: cluster.clone(),
                    secret,
                }));
        })
    }
}

fn decode(bytes: Option<Vec<u8>>) -> Result<Document, Error> {
    let Some(bytes) = bytes else {
        return Ok(Document {
            version: VERSION,
            exposures: Vec::new(),
            cleanups: Vec::new(),
        });
    };
    let document: Document = serde_json::from_slice(&bytes).map_err(|_| malformed())?;
    let keys: BTreeSet<_> = document
        .exposures
        .iter()
        .map(|record| &record.key)
        .collect();
    let clusters: BTreeSet<_> = document
        .cleanups
        .iter()
        .map(|entry| &entry.cluster)
        .collect();
    if document.version != VERSION
        || keys.len() != document.exposures.len()
        || clusters.len() != document.cleanups.len()
    {
        return Err(malformed());
    }
    Ok(document)
}

fn malformed() -> Error {
    Error::new(
        ErrorCode::State,
        "The tunnel state record is malformed or from an unsupported version. IX changed nothing.",
    )
}
