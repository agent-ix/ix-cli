// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Canonical scoped installation locks (FR-086).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::index::encode;
use crate::release::{canonicalize_contributions, declares};
use crate::storage::{open_regular, publish_bytes, read_bounded};
use crate::{
    ArtifactIdentity, CatalogError, CatalogErrorCode, ContributionDeclaration, ModuleId,
    TargetPlatform,
};

const SCHEMA_VERSION: u8 = 1;
pub(crate) const MAX_LOCK_ARTIFACTS: usize = 128;
/// Maximum encoded resolution lockfile size in bytes.
pub const MAX_RESOLUTION_LOCK_BYTES: usize = 1024 * 1024;

/// Canonical scope selected by the host. Selecting a scope conveys no approval.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct InstallScope(Scope);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Scope {
    User { root: PathBuf },
    Project { root: PathBuf, project: PathBuf },
}

impl InstallScope {
    pub(crate) fn from_stored(root: &Path, project: Option<&Path>) -> Option<Self> {
        fn absolute(path: &Path) -> bool {
            path.is_absolute()
                && path.to_str().is_some()
                && path.components().all(|component| {
                    !matches!(
                        component,
                        std::path::Component::ParentDir | std::path::Component::CurDir
                    )
                })
        }
        if !absolute(root) || project.is_some_and(|path| !absolute(path)) {
            return None;
        }
        Some(Self(match project {
            Some(project) => Scope::Project {
                root: root.to_owned(),
                project: project.to_owned(),
            },
            None => Scope::User {
                root: root.to_owned(),
            },
        }))
    }

    /// Selects the user scope for an existing IX state root.
    ///
    /// # Errors
    /// Returns `resolution_request_invalid` when the directory cannot be canonicalized or encoded.
    #[implements("FR-086-AC-1")]
    pub fn user(root: &Path) -> Result<Self, CatalogError> {
        Ok(Self(Scope::User {
            root: canonical_directory(root)?,
        }))
    }

    /// Selects an existing project directory under the given host state identity.
    ///
    /// # Errors
    /// Returns `resolution_request_invalid` when either directory cannot be canonicalized or encoded.
    #[implements("FR-086-AC-1")]
    pub fn project(root: &Path, project: &Path) -> Result<Self, CatalogError> {
        Ok(Self(Scope::Project {
            root: canonical_directory(root)?,
            project: canonical_directory(project)?,
        }))
    }

    /// Canonical state root for either scope kind.
    #[must_use]
    pub fn state_root(&self) -> &Path {
        match &self.0 {
            Scope::User { root } | Scope::Project { root, .. } => root,
        }
    }

    /// Canonical project directory if the caller selected project scope.
    #[must_use]
    pub fn project_root(&self) -> Option<&Path> {
        match &self.0 {
            Scope::User { .. } => None,
            Scope::Project { project, .. } => Some(project),
        }
    }
}

fn canonical_directory(path: &Path) -> Result<PathBuf, CatalogError> {
    let resolved = path.canonicalize().map_err(|error| {
        CatalogError::new(
            CatalogErrorCode::ResolutionRequestInvalid,
            "could not resolve installation scope directory",
        )
        .with_context("io", error.kind().to_string())
    })?;
    if !resolved.is_dir() || resolved.to_str().is_none() {
        return Err(CatalogError::new(
            CatalogErrorCode::ResolutionRequestInvalid,
            "installation scope requires a UTF-8 directory path",
        ));
    }
    Ok(resolved)
}

/// One artifact and its exact dependency and contribution edges within a lock.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LockedArtifact {
    pub(crate) artifact: ArtifactIdentity,
    pub(crate) dependencies: Vec<ModuleId>,
    pub(crate) contributions: Vec<ContributionDeclaration>,
}

impl LockedArtifact {
    /// Exact selected artifact identity, before verification.
    #[must_use]
    pub fn identity(&self) -> &ArtifactIdentity {
        &self.artifact
    }

    /// Direct module edges, each naming the unique artifact for that ID in this lock.
    #[must_use]
    pub fn dependencies(&self) -> &[ModuleId] {
        &self.dependencies
    }

    /// Named contributions with their members bound to artifacts in this lock.
    #[must_use]
    pub fn contributions(&self) -> &[ContributionDeclaration] {
        &self.contributions
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct LockDocument {
    schema_version: u8,
    scope: Scope,
    platform: TargetPlatform,
    roots: Vec<ModuleId>,
    artifacts: Vec<LockedArtifact>,
}

/// Validated lockfile for one scope and target. A lock carries no authority to install or activate.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ResolutionLock(LockDocument);

impl ResolutionLock {
    pub(crate) fn from_selection(
        scope: &InstallScope,
        platform: &TargetPlatform,
        roots: Vec<ModuleId>,
        artifacts: Vec<LockedArtifact>,
    ) -> Result<Self, CatalogError> {
        let mut document = LockDocument {
            schema_version: SCHEMA_VERSION,
            scope: scope.0.clone(),
            platform: platform.clone(),
            roots,
            artifacts,
        };
        document.canonicalize()?;
        document.validate_graph()?;
        let lock = Self(document);
        lock.encode()?;
        Ok(lock)
    }

    /// Returns the explicitly selected scope.
    #[must_use]
    pub fn scope(&self) -> InstallScope {
        InstallScope(self.0.scope.clone())
    }

    /// Returns the exact platform shared by the locked artifacts.
    #[must_use]
    pub fn platform(&self) -> &TargetPlatform {
        &self.0.platform
    }

    /// Returns the requested qualified root IDs, in canonical order.
    #[must_use]
    pub fn roots(&self) -> &[ModuleId] {
        &self.0.roots
    }

    /// Returns all pinned artifacts, sorted by module ID.
    #[must_use]
    pub fn artifacts(&self) -> &[LockedArtifact] {
        &self.0.artifacts
    }

    /// Encodes the lock in canonical V1 JSON for caller-owned persistence.
    ///
    /// # Errors
    /// Returns a lock diagnostic if it cannot be encoded within the byte limit.
    #[implements("FR-086-AC-1", "FR-086-AC-2")]
    pub fn encode(&self) -> Result<Vec<u8>, CatalogError> {
        encode(self, MAX_RESOLUTION_LOCK_BYTES).map_err(|error| {
            if error.code() == CatalogErrorCode::IndexTooLarge {
                lock_too_large()
            } else {
                lock_invalid("could not encode resolution lock")
            }
        })
    }

    /// Reads a regular lockfile using a scope selected independently by the caller.
    ///
    /// # Errors
    /// Returns a lock diagnostic if the file is unavailable, oversized, invalid or for another scope.
    #[implements("FR-086-AC-1", "FR-086-AC-2")]
    pub fn read_file(path: &Path, expected_scope: &InstallScope) -> Result<Self, CatalogError> {
        let file = open_regular(path).map_err(|error| {
            lock_invalid("could not open resolution lock")
                .with_context("io", error.kind().to_string())
        })?;
        let bytes = read_bounded(file, MAX_RESOLUTION_LOCK_BYTES).map_err(|error| {
            if error.code() == CatalogErrorCode::IndexTooLarge {
                lock_too_large()
            } else {
                lock_invalid("could not read resolution lock")
            }
        })?;
        Self::decode(&bytes, expected_scope)
    }

    /// Writes the lock in one step. An existing path must hold a valid lock for the same scope.
    ///
    /// # Errors
    /// Returns a lock diagnostic for a path with other content, and `write_failed` if the file
    /// cannot be published.
    #[implements("FR-115-AC-7")]
    pub fn write_file(&self, path: &Path) -> Result<(), CatalogError> {
        let failed = |error: Option<std::io::Error>| {
            let failure = CatalogError::new(
                CatalogErrorCode::WriteFailed,
                "could not write the resolution lock",
            );
            match error {
                Some(error) => failure.with_context("io", error.kind().to_string()),
                None => failure,
            }
        };
        match path.symlink_metadata() {
            Ok(_) => drop(Self::read_file(path, &self.scope())?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed(Some(error))),
        }
        let directory = match path.parent() {
            Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
            Some(parent) => parent,
            None => return Err(failed(None)),
        };
        publish_bytes(directory, path, &self.encode()?).map_err(|_| failed(None))
    }

    /// Decodes and validates a lock for the independently selected scope.
    ///
    /// # Errors
    /// Returns `resolution_lock_too_large` for oversized input and `resolution_lock_invalid` for
    /// malformed documents or a scope mismatch.
    #[implements("FR-086-AC-1", "FR-086-AC-2")]
    pub fn decode(bytes: &[u8], expected_scope: &InstallScope) -> Result<Self, CatalogError> {
        if bytes.len() > MAX_RESOLUTION_LOCK_BYTES {
            return Err(lock_too_large());
        }
        let mut document: LockDocument = serde_json::from_slice(bytes).map_err(|error| {
            lock_invalid("invalid resolution lock").with_context(
                "location",
                format!("line {} column {}", error.line(), error.column()),
            )
        })?;
        if document.scope != expected_scope.0 {
            return Err(lock_invalid(
                "resolution lock scope does not match the selected scope",
            ));
        }
        document.scope = expected_scope.0.clone();
        document.canonicalize()?;
        document.validate_graph().map_err(|error| {
            if error.code() == CatalogErrorCode::DependencyCycle {
                lock_invalid("resolution lock contains a cyclic dependency graph")
            } else {
                error
            }
        })?;
        Ok(Self(document))
    }
}

impl LockDocument {
    #[implements("FR-086-AC-2")]
    fn canonicalize(&mut self) -> Result<(), CatalogError> {
        if self.schema_version != SCHEMA_VERSION
            || self.roots.is_empty()
            || self.artifacts.len() > MAX_LOCK_ARTIFACTS
        {
            return Err(lock_invalid(
                "unsupported schema or invalid resolution lock size",
            ));
        }
        self.roots.sort_unstable();
        self.artifacts
            .sort_unstable_by(|left, right| left.artifact.module.cmp(&right.artifact.module));
        if duplicates(&self.roots)
            || self.artifacts.windows(2).any(|pair| {
                matches!(pair, [left, right] if left.artifact.module == right.artifact.module)
            })
        {
            return Err(lock_invalid("duplicate module in resolution lock"));
        }
        for artifact in &mut self.artifacts {
            artifact.dependencies.sort_unstable();
            if artifact.artifact.platform != self.platform
                || duplicates(&artifact.dependencies)
                || !canonicalize_contributions(&mut artifact.contributions)
            {
                return Err(lock_invalid("invalid artifact metadata in resolution lock")
                    .with_context("module", artifact.artifact.module.to_string()));
            }
        }
        Ok(())
    }

    fn validate_graph(&self) -> Result<(), CatalogError> {
        let artifacts: BTreeMap<_, _> = self
            .artifacts
            .iter()
            .map(|entry| (&entry.artifact.module, entry))
            .collect();
        let mut pending: Vec<_> = self.roots.iter().collect();
        let mut reachable = BTreeSet::new();
        while let Some(module) = pending.pop() {
            if reachable.insert(module) {
                let entry = artifacts.get(module).ok_or_else(|| {
                    lock_invalid("resolution lock references an absent module")
                        .with_context("module", module.to_string())
                })?;
                pending.extend(&entry.dependencies);
                validate_members(entry, &artifacts)?;
            }
        }
        if reachable.len() != artifacts.len() {
            return Err(lock_invalid(
                "resolution lock contains an unreachable artifact",
            ));
        }
        check_cycles(
            artifacts
                .into_iter()
                .map(|(id, artifact)| (id, artifact.dependencies.iter())),
        )
    }
}

fn validate_members(
    entry: &LockedArtifact,
    artifacts: &BTreeMap<&ModuleId, &LockedArtifact>,
) -> Result<(), CatalogError> {
    for member in entry
        .contributions
        .iter()
        .flat_map(|contribution| &contribution.members)
    {
        let local = member.module == entry.artifact.module;
        let included = local || entry.dependencies.binary_search(&member.module).is_ok();
        let declared = artifacts
            .get(&member.module)
            .is_some_and(|target| declares(&target.contributions, member));
        if !included || !declared {
            return Err(
                lock_invalid("resolution lock contribution member does not resolve")
                    .with_context("module", member.module.to_string())
                    .with_context("contribution", member.name.as_str()),
            );
        }
    }
    Ok(())
}

#[implements("FR-085-AC-3", "FR-086-AC-2")]
pub(crate) fn check_cycles<'a, E>(
    nodes: impl IntoIterator<Item = (&'a ModuleId, E)>,
) -> Result<(), CatalogError>
where
    E: Iterator<Item = &'a ModuleId> + Clone,
{
    let mut remaining: BTreeMap<_, _> = nodes.into_iter().collect();
    let selected: BTreeSet<_> = remaining.keys().copied().collect();
    let mut complete = BTreeSet::new();
    while !remaining.is_empty() {
        let previous = remaining.len();
        remaining.retain(|module, dependencies| {
            if dependencies
                .clone()
                .all(|dependency| !selected.contains(dependency) || complete.contains(dependency))
            {
                complete.insert(*module);
                false
            } else {
                true
            }
        });
        if remaining.len() == previous {
            return Err(CatalogError::new(
                CatalogErrorCode::DependencyCycle,
                "selected artifacts contain a dependency cycle",
            ));
        }
    }
    Ok(())
}

fn duplicates<T: Eq>(items: &[T]) -> bool {
    items
        .windows(2)
        .any(|pair| matches!(pair, [left, right] if left == right))
}

fn lock_invalid(message: &str) -> CatalogError {
    CatalogError::new(CatalogErrorCode::ResolutionLockInvalid, message)
}

fn lock_too_large() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::ResolutionLockTooLarge,
        "resolution lock exceeds its byte limit",
    )
}
