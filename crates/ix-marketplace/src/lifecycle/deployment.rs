// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Server charts and profile defaults that a module artifact supplies (FR-170).

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use ix_module::manifest::{ContributionKind, ModuleId, ModuleManifest};
use ix_trace_rs::implements;
use serde::Deserialize;

use super::artifact::{contained_file, digest, validate_member};
use super::model::{LifecycleCause, LifecycleCode, LifecycleError, Result};
use crate::ArtifactDigest;
use crate::storage::read_bounded;

/// Optional definition next to the module manifest.
pub const DEPLOYMENT_FILE: &str = "ix-deploy.toml";

/// Largest chart archive or defaults file that a definition can name.
pub const MAX_DEPLOYMENT_INPUT_BYTES: usize = 8 * 1024 * 1024;

const MAX_DEFINITION_BYTES: usize = 256 * 1024;
const SCHEMA: u32 = 1;

/// The definition of one module artifact, checked against its manifest and content.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DeploymentDefinition {
    schema: u32,
    #[serde(default)]
    servers: Vec<ServerChart>,
    #[serde(default)]
    profiles: Vec<ProfileDefaults>,
}

/// Packaged Helm chart of one declared server.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ServerChart {
    /// Server name in the module manifest.
    pub name: String,
    /// Chart archive relative to the artifact root.
    pub chart: String,
    /// Digest of the chart archive.
    pub digest: ArtifactDigest,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct ProfileDefaults {
    name: String,
    #[serde(default)]
    values: Vec<MemberValues>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct MemberValues {
    module: ModuleId,
    server: String,
    file: String,
}

impl DeploymentDefinition {
    /// Reads and checks the definition in a materialized artifact.
    ///
    /// An artifact without the file has no charts and no defaults.
    ///
    /// # Errors
    /// Returns `admission_rejected` with `invalid_deployment_definition`.
    #[implements("FR-170-AC-1", "FR-170-AC-2", "FR-170-AC-3")]
    pub fn read(artifact: &Path, manifest: &ModuleManifest) -> Result<Self> {
        if matches!(
            artifact.join(DEPLOYMENT_FILE).symlink_metadata(),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ) {
            return Ok(Self::default());
        }
        let bytes = contained_file(artifact, DEPLOYMENT_FILE)
            .ok()
            .and_then(|file| read_bounded(file, MAX_DEFINITION_BYTES).ok())
            .ok_or_else(|| refused("The deployment definition is unreadable or too large."))?;
        let definition: Self = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| toml::from_str(text).ok())
            .ok_or_else(|| refused("The deployment definition does not match its schema."))?;
        if definition.schema != SCHEMA {
            return Err(refused("The deployment definition has an unknown schema."));
        }
        definition.check_servers(artifact, manifest)?;
        definition.check_profiles(artifact, manifest)?;
        Ok(definition)
    }

    /// Returns the chart of a server that the module declares.
    #[must_use]
    pub fn chart(&self, server: &str) -> Option<&ServerChart> {
        self.servers.iter().find(|entry| entry.name == server)
    }

    /// Returns the artifact-relative defaults that a profile gives to one server.
    #[must_use]
    pub fn defaults(&self, profile: &str, module: &ModuleId, server: &str) -> Option<&str> {
        self.profiles
            .iter()
            .find(|entry| entry.name == profile)?
            .values
            .iter()
            .find(|entry| entry.module == *module && entry.server == server)
            .map(|entry| entry.file.as_str())
    }

    fn check_servers(&self, artifact: &Path, manifest: &ModuleManifest) -> Result<()> {
        let mut seen = BTreeSet::new();
        for entry in &self.servers {
            if !manifest
                .servers
                .iter()
                .any(|server| server.name == entry.name)
                || !seen.insert(&entry.name)
            {
                return Err(refused(
                    "A deployment chart needs one server that the module declares.",
                ));
            }
            if digest(&input(artifact, &entry.chart)?)? != entry.digest {
                return Err(refused("A deployment chart does not match its digest."));
            }
        }
        Ok(())
    }

    fn check_profiles(&self, artifact: &Path, manifest: &ModuleManifest) -> Result<()> {
        let mut seen = BTreeSet::new();
        for entry in &self.profiles {
            let profile = manifest
                .profiles
                .iter()
                .find(|profile| profile.name == entry.name)
                .filter(|_| seen.insert(&entry.name))
                .ok_or_else(|| {
                    refused("Deployment defaults need one profile that the module declares.")
                })?;
            let mut members = BTreeSet::new();
            for values in &entry.values {
                if !profile.members.iter().any(|member| {
                    member.kind == ContributionKind::Server
                        && member.module == values.module
                        && member.name == values.server
                }) || !members.insert((&values.module, &values.server))
                {
                    return Err(refused(
                        "Deployment defaults need one server member of their profile.",
                    ));
                }
                input(artifact, &values.file)?;
            }
        }
        Ok(())
    }
}

/// Reads a named file without leaving the artifact or following a link.
fn input(artifact: &Path, path: &str) -> Result<Vec<u8>> {
    validate_member(path)
        .ok()
        .and_then(|()| contained_file(artifact, path).ok())
        .and_then(|file| read_bounded(file, MAX_DEPLOYMENT_INPUT_BYTES).ok())
        .ok_or_else(|| refused("A deployment input is not a bounded regular file in the artifact."))
}

const fn refused(message: &'static str) -> LifecycleError {
    LifecycleError::new(LifecycleCode::AdmissionRejected, message)
        .with_cause(LifecycleCause::DeploymentDefinition)
}
