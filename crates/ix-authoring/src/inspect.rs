// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Static validation of a module directory or package (FR-136).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use ix_marketplace::lifecycle::{ArtifactLimits, DeploymentDefinition, ModuleCandidate};
use ix_marketplace::{ContributionDeclaration, TargetPlatform, manifest_contributions};
use ix_module::manifest::{
    AdmissionContext, AdmittedModule, MANIFEST_FILE, MAX_MANIFEST_BYTES, ModuleId, ModuleManifest,
    admit_artifact,
};
use ix_trace_rs::implements;
use semver::Version;
use serde::Serialize;

use crate::AuthoringError;

/// Host properties that decide whether a module can be admitted.
pub struct HostSurface {
    /// Running host version.
    pub version: Version,
    /// Structured protocol majors that the host implements.
    pub protocols: Vec<u32>,
    /// Command roots that the host owns.
    pub reserved_roots: BTreeSet<String>,
    /// Reserved command paths and the only modules that may declare them.
    pub reserved_routes: BTreeMap<Vec<String>, ModuleId>,
}

/// A private copy of a module that passed every static check.
///
/// The value confers no trust or authority. Installation repeats its own checks.
pub struct InspectedModule {
    candidate: ModuleCandidate,
    source: PathBuf,
    platform: TargetPlatform,
    admitted: AdmittedModule,
    contributions: Vec<ContributionDeclaration>,
}

impl InspectedModule {
    /// Copies and checks the module directory or package file at `path`.
    ///
    /// # Errors
    /// Returns the first failed check.
    #[implements("FR-136-AC-1", "FR-136-AC-3", "FR-136-AC-4", "FR-170-AC-4")]
    pub fn open(
        path: &Path,
        platform: &TargetPlatform,
        host: &HostSurface,
    ) -> Result<Self, AuthoringError> {
        if path.is_dir() && path.join(".git").symlink_metadata().is_ok() {
            return Err(AuthoringError::VersionControlPresent);
        }
        let candidate =
            ModuleCandidate::open(&std::env::temp_dir(), path, ArtifactLimits::default())?;
        let admitted = admit(&candidate.content(), platform, host)?;
        let manifest = admitted.manifest();
        let entrypoints = manifest
            .commands
            .iter()
            .flat_map(|command| &command.routes)
            .map(|route| &route.executable)
            .chain(manifest.servers.iter().map(|server| &server.start))
            .map(|executable| &executable.entrypoint);
        for entrypoint in entrypoints {
            if !candidate.is_executable(entrypoint) {
                return Err(AuthoringError::EntrypointNotExecutable(entrypoint.clone()));
            }
        }
        let contributions = manifest_contributions(manifest)?;
        DeploymentDefinition::read(&candidate.content(), manifest)?;
        Ok(Self {
            candidate,
            source: path.canonicalize()?,
            platform: platform.clone(),
            admitted,
            contributions,
        })
    }

    /// Returns the admitted module, whose entrypoints lie inside the copy.
    #[must_use]
    pub fn admitted(&self) -> &AdmittedModule {
        &self.admitted
    }

    /// Returns the copied module directory.
    #[must_use]
    pub fn content(&self) -> PathBuf {
        self.candidate.content()
    }

    /// Returns the result that the author sees.
    #[must_use]
    pub fn report(&self) -> ModuleReport<'_> {
        let manifest = self.admitted.manifest();
        ModuleReport {
            module: &manifest.id,
            version: &manifest.version,
            platform: self.platform.as_str(),
            protocol: self.admitted.protocol(),
            contributions: &self.contributions,
        }
    }

    pub(crate) fn candidate(&self) -> &ModuleCandidate {
        &self.candidate
    }

    /// Returns the canonical path that was copied.
    pub(crate) fn source(&self) -> &Path {
        &self.source
    }

    pub(crate) fn platform(&self) -> &TargetPlatform {
        &self.platform
    }

    pub(crate) fn contributions(&self) -> &[ContributionDeclaration] {
        &self.contributions
    }
}

/// Validated identity and declarations of a module.
#[derive(Debug, Serialize)]
pub struct ModuleReport<'a> {
    /// Qualified module identity.
    pub module: &'a ModuleId,
    /// Declared release version.
    pub version: &'a Version,
    /// Platform for which the module was admitted.
    pub platform: &'a str,
    /// Selected structured protocol major, when a route needs one.
    pub protocol: Option<u32>,
    /// Contributions that a catalog release lists.
    pub contributions: &'a [ContributionDeclaration],
}

fn admit(
    content: &Path,
    platform: &TargetPlatform,
    host: &HostSurface,
) -> Result<AdmittedModule, AuthoringError> {
    // An author's module has no independent identity to compare with. When its own
    // cannot be read, admission reports why before it compares identities.
    let declared = match declared_id(content) {
        Some(id) => id,
        None => ModuleId::try_new("unidentified", "module")?,
    };
    let unowned = BTreeMap::new();
    Ok(admit_artifact(&AdmissionContext {
        host_version: &host.version,
        platform: platform.as_str(),
        protocols: &host.protocols,
        artifact_root: content,
        verified_id: &declared,
        reserved_roots: &host.reserved_roots,
        reserved_routes: &host.reserved_routes,
        root_owners: &unowned,
        storage_owners: &unowned,
        reserved_storage: &BTreeSet::new(),
    })?)
}

fn declared_id(content: &Path) -> Option<ModuleId> {
    let source = read_text(&content.join(MANIFEST_FILE), MAX_MANIFEST_BYTES)?;
    ModuleManifest::parse(&source)
        .ok()
        .map(|manifest| manifest.id)
}

/// Reads UTF-8 text of at most `limit` bytes from the private copy.
pub(crate) fn read_text(path: &Path, limit: usize) -> Option<String> {
    let mut text = String::new();
    let bound = u64::try_from(limit).ok()?.checked_add(1)?;
    File::open(path)
        .ok()?
        .take(bound)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= limit).then_some(text)
}
