// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Installer admission through the canonical module contract.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ix_module::manifest::{
    self, AdmittedModule, DispatchMode, MANIFEST_FILE, MAX_MANIFEST_BYTES, ManifestErrorCode,
    ModuleId, ModuleManifest,
};
use ix_module::protocol::PROTOCOL_VERSION;
use ix_trace_rs::implements;
use semver::Version;

use super::deployment::DeploymentDefinition;
use super::engine::LinkCandidate;
use super::model::{
    Admission, AdmissionContext, Admitted, LifecycleCause, LifecycleCode, LifecycleError, Result,
};
use crate::official::LINK_SOURCE_ID;
use crate::storage::{open_regular, read_bounded};
use crate::{
    ArtifactIdentity, CatalogSourceId, ContributionDeclaration, InstallScope, LockedArtifact,
    ModuleOrigin, ResolutionLock, TargetPlatform, manifest_contributions,
};

/// Canonical admission for one running host.
#[derive(Clone, Debug)]
pub struct CanonicalAdmission {
    host_version: Version,
    platform: TargetPlatform,
    reserved_storage: BTreeSet<String>,
    reserved_routes: BTreeMap<Vec<String>, ModuleId>,
    tool_roots: BTreeSet<String>,
}

impl CanonicalAdmission {
    /// Binds admission to the running host and the storage namespaces it reserves.
    #[must_use]
    pub const fn new(
        host_version: Version,
        platform: TargetPlatform,
        reserved_storage: BTreeSet<String>,
    ) -> Self {
        Self {
            host_version,
            platform,
            reserved_storage,
            reserved_routes: BTreeMap::new(),
            tool_roots: BTreeSet::new(),
        }
    }

    /// Assigns exact reserved command paths to the only modules that may declare them.
    #[must_use]
    pub fn with_reserved_routes(mut self, routes: BTreeMap<Vec<String>, ModuleId>) -> Self {
        self.reserved_routes = routes;
        self
    }

    /// Restrict these reserved roots to native commands from first-party or linked modules.
    #[must_use]
    pub fn with_tool_roots(mut self, roots: BTreeSet<String>) -> Self {
        self.tool_roots = roots;
        self
    }

    /// Version of the running host.
    #[must_use]
    pub const fn host_version(&self) -> &Version {
        &self.host_version
    }

    /// Platform for which artifacts are admitted.
    #[must_use]
    pub const fn platform(&self) -> &TargetPlatform {
        &self.platform
    }

    /// Admits an artifact directory for its verified identity.
    ///
    /// # Errors
    /// Returns `admission_rejected` with the contract's typed cause.
    #[implements(
        "FR-061-AC-5",
        "FR-200-AC-1",
        "FR-200-AC-3",
        "FR-200-AC-8",
        "FR-202-AC-3",
        "FR-202-AC-4"
    )]
    pub fn module(
        &self,
        reserved_roots: &BTreeSet<String>,
        identity: &ArtifactIdentity,
        artifact: &Path,
    ) -> Result<AdmittedModule> {
        self.module_from(reserved_roots, identity, artifact, identity.origin())
    }

    #[implements("FR-200-AC-8", "FR-202-AC-4", "FR-202-AC-5")]
    pub(super) fn module_from(
        &self,
        reserved_roots: &BTreeSet<String>,
        identity: &ArtifactIdentity,
        artifact: &Path,
        origin: ModuleOrigin,
    ) -> Result<AdmittedModule> {
        let admitted = manifest::admit_artifact(&manifest::AdmissionContext {
            host_version: &self.host_version,
            platform: self.platform.as_str(),
            protocols: &[PROTOCOL_VERSION],
            artifact_root: artifact,
            verified_id: &identity.module,
            reserved_roots,
            reserved_routes: &self.reserved_routes,
            // Publication checks root owners across every scope that shares a registry.
            root_owners: &BTreeMap::new(),
            // Distinct module IDs derive distinct namespaces, so only a host
            // reservation can conflict.
            storage_owners: &BTreeMap::new(),
            reserved_storage: &self.reserved_storage,
        })
        .map_err(|error| rejected(LifecycleCause::Manifest(error.code())))?;
        if admitted.manifest().version != identity.version {
            return Err(rejected(LifecycleCause::VersionMismatch));
        }
        for command in &admitted.manifest().commands {
            if origin == ModuleOrigin::Community
                && self
                    .reserved_routes
                    .keys()
                    .any(|route| route.first() == Some(&command.root))
            {
                return Err(rejected(LifecycleCause::Manifest(
                    ManifestErrorCode::ReservedRoute,
                )));
            }
            if self.tool_roots.contains(&command.root)
                && command
                    .routes
                    .iter()
                    .any(|route| route.executable.mode != DispatchMode::Passthrough)
            {
                return Err(rejected(LifecycleCause::Manifest(
                    ManifestErrorCode::ReservedRoute,
                )));
            }
        }
        Ok(admitted)
    }
}

impl CanonicalAdmission {
    /// Selects a captured link and the exact dependencies its members need.
    ///
    /// Installation admits the same captured content again before publication.
    ///
    /// # Errors
    /// Returns `admission_rejected` for an unusable manifest and `resolution_conflict`
    /// when `dependencies` does not supply an external member.
    #[implements("FR-118-AC-3")]
    pub fn link_lock(
        &self,
        scope: &InstallScope,
        link: &LinkCandidate,
        dependencies: Option<&ResolutionLock>,
    ) -> Result<ResolutionLock> {
        let manifest = captured_manifest(link)?;
        let contributions = contributions(&manifest)?;
        let external: BTreeSet<_> = contributions
            .iter()
            .flat_map(|item| &item.members)
            .map(|member| &member.module)
            .filter(|module| **module != manifest.id)
            .cloned()
            .collect();
        let available = dependencies.map_or(&[][..], ResolutionLock::artifacts);
        let mut selected = BTreeMap::new();
        let mut pending: Vec<_> = external.iter().collect();
        while let Some(module) = pending.pop() {
            let node = available
                .iter()
                .find(|node| node.identity().module == *module)
                .ok_or_else(unselected)?;
            if selected.insert(module, node).is_none() {
                pending.extend(node.dependencies());
            }
        }
        let artifact = ArtifactIdentity {
            source: CatalogSourceId::try_new(LINK_SOURCE_ID).map_err(|_| unselected())?,
            module: manifest.id.clone(),
            version: manifest.version.clone(),
            platform: self.platform.clone(),
            digest: link.digest().clone(),
        };
        let mut artifacts: Vec<_> = selected.into_values().cloned().collect();
        artifacts.push(LockedArtifact {
            artifact,
            dependencies: external.into_iter().collect(),
            contributions,
        });
        ResolutionLock::from_selection(scope, &self.platform, vec![manifest.id], artifacts)
            .map_err(|_| unselected())
    }
}

impl Admission for CanonicalAdmission {
    type Manifest = ModuleManifest;

    #[implements("FR-061-AC-5", "FR-180-AC-4")]
    fn admit(
        &self,
        context: AdmissionContext<'_>,
        identity: &ArtifactIdentity,
        sealed: &Path,
    ) -> Result<Admitted<ModuleManifest>> {
        let admitted = self.module_from(context.reserved_roots, identity, sealed, context.party)?;
        let manifest = admitted.manifest().clone();
        let contributions = contributions(&manifest)?;
        DeploymentDefinition::read(sealed, &manifest)?;
        Ok(Admitted {
            manifest,
            contributions,
        })
    }
}

fn contributions(manifest: &ModuleManifest) -> Result<Vec<ContributionDeclaration>> {
    manifest_contributions(manifest).map_err(|_| {
        rejected(LifecycleCause::Manifest(
            ManifestErrorCode::InvalidDeclaration,
        ))
    })
}

fn captured_manifest(link: &LinkCandidate) -> Result<ModuleManifest> {
    let refused = |code| rejected(LifecycleCause::Manifest(code));
    let file = open_regular(&link.captured_content().join(MANIFEST_FILE))
        .map_err(|_| refused(ManifestErrorCode::MissingManifest))?;
    let bytes = read_bounded(file, MAX_MANIFEST_BYTES)
        .map_err(|_| refused(ManifestErrorCode::ManifestTooLarge))?;
    let source = str::from_utf8(&bytes).map_err(|_| refused(ManifestErrorCode::InvalidDocument))?;
    ModuleManifest::parse(source).map_err(|error| refused(error.code()))
}

fn unselected() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ResolutionConflict,
        "The link requires an exact dependency lock for its external members.",
    )
}

fn rejected(cause: LifecycleCause) -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::AdmissionRejected,
        "The module manifest does not admit this artifact on this host.",
    )
    .with_cause(cause)
}
