// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exact artifact reads from every kind of configured catalog source.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::PathBuf;

use ix_trace_rs::implements;

use super::artifact::{
    ArtifactLimits, BesideIndex, LocalArtifacts, artifact_missing, beside_index, entry_for,
    metadata_missing, package_locator, too_large,
};
use super::model::{ArtifactAccess, ArtifactOrigin, ArtifactProvider, ArtifactRequest, Result};
use crate::{
    CatalogCache, CatalogEntry, CatalogErrorCode, CatalogIndex, CatalogRelease, CatalogSource,
    CatalogSourceId, PackageFetcher, SourceLocation,
};

/// Artifact reads through the transport bound to each configured source.
///
/// Offline requests use local files, the bundled catalog and cached metadata only.
pub struct CatalogArtifacts<'a, F> {
    sources: &'a [CatalogSource],
    cache: &'a CatalogCache,
    fetcher: &'a F,
    limits: ArtifactLimits,
    planning_access: ArtifactAccess,
    fetched: RefCell<BTreeMap<CatalogSourceId, CatalogIndex>>,
}

impl<'a, F: PackageFetcher> CatalogArtifacts<'a, F> {
    /// Binds retrieval to the operator's sources, metadata cache and transport.
    #[must_use]
    pub const fn new(
        sources: &'a [CatalogSource],
        cache: &'a CatalogCache,
        fetcher: &'a F,
        limits: ArtifactLimits,
        planning_access: ArtifactAccess,
    ) -> Self {
        Self {
            sources,
            cache,
            fetcher,
            limits,
            planning_access,
            fetched: RefCell::new(BTreeMap::new()),
        }
    }

    fn source(&self, request: ArtifactRequest<'_>) -> Result<&'a CatalogSource> {
        if *request.origin != ArtifactOrigin::Catalog {
            return Err(metadata_missing());
        }
        self.sources
            .iter()
            .find(|item| *item.id() == request.identity.source)
            .ok_or_else(metadata_missing)
    }

    /// The release and the package directory of the bundled catalog, if it has the exact artifact.
    #[implements("FR-116-AC-4", "FR-187-AC-1")]
    fn bundled(
        &self,
        source: &CatalogSource,
        request: ArtifactRequest<'_>,
    ) -> Option<(PathBuf, CatalogEntry)> {
        let (directory, index) = self.cache.bundled(source).ok()??;
        let entry = entry_for(&index, request.identity).ok()?;
        Some((directory, entry.clone()))
    }

    /// The package of the exact artifact beside the index of the bundled catalog.
    #[implements("FR-116-AC-4", "FR-187-AC-1")]
    fn bundled_package(&self, source: &CatalogSource, request: ArtifactRequest<'_>) -> BesideIndex {
        self.bundled(source, request)
            .and_then(|(directory, entry)| {
                let release = entry.release()?;
                Some(beside_index(&directory, release, request.identity))
            })
            .unwrap_or(BesideIndex::Absent)
    }

    fn remote_entry(
        &self,
        source: &CatalogSource,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<CatalogEntry> {
        let index = match access {
            ArtifactAccess::Offline => {
                self.cache
                    .read(source)
                    .map_err(|_| metadata_missing())?
                    .ok_or_else(metadata_missing)?
                    .index
            }
            ArtifactAccess::Online => {
                if let Some(index) = self.fetched.borrow().get(source.id()) {
                    return entry_for(index, request.identity).cloned();
                }
                let bytes = self.fetcher.fetch(source).map_err(|_| metadata_missing())?;
                let mut index = CatalogIndex::decode(&bytes).map_err(|_| metadata_missing())?;
                self.cache
                    .validate_source(source, &index)
                    .map_err(|_| metadata_missing())?;
                if self.cache.trusted(source) {
                    let approved = self.cache.read(source).map_err(|_| metadata_missing())?;
                    if approved.as_ref().map_or(&[][..], |s| s.index.assignments())
                        != index.assignments()
                    {
                        return Err(super::engine::approval_required());
                    }
                }
                self.cache
                    .observe(source, &mut index)
                    .map_err(|_| metadata_missing())?;
                self.fetched
                    .borrow_mut()
                    .insert(source.id().clone(), index.clone());
                index
            }
        };
        entry_for(&index, request.identity).cloned()
    }

    /// Obtains a package that no local directory holds.
    #[implements("FR-116-AC-3", "FR-116-AC-5", "FR-116-AC-7")]
    fn fetch(
        &self,
        source: &CatalogSource,
        release: &CatalogRelease,
        request: ArtifactRequest<'_>,
    ) -> Result<Box<dyn Read>> {
        let missing = || artifact_missing(ArtifactAccess::Online);
        let locator = package_locator(release, request.identity).ok_or_else(missing)?;
        let limit = usize::try_from(self.limits.package_bytes).unwrap_or(usize::MAX);
        let bytes = match &release.packages {
            Some(packages) => self.fetcher.fetch_release_asset(packages, locator, limit),
            None => self.fetcher.fetch_package(source, locator, limit),
        }
        .map_err(|error| match error.code() {
            CatalogErrorCode::IndexTooLarge => too_large(),
            _ => missing(),
        })?;
        Ok(Box::new(Cursor::new(bytes)))
    }

    #[implements("FR-202-AC-1")]
    fn selected_entry(
        &self,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<CatalogEntry> {
        let source = self.source(request)?;
        if matches!(source.location(), SourceLocation::Local { .. }) {
            return LocalArtifacts::new(self.sources)
                .entry(request, Some(self.cache))
                .map(|(_, entry)| entry);
        }
        if let Some((_, entry)) = self.bundled(source, request) {
            return Ok(entry);
        }
        self.remote_entry(source, request, access)
    }
}

impl<F: PackageFetcher> ArtifactProvider for CatalogArtifacts<'_, F> {
    #[implements("FR-202-AC-1")]
    fn review(&self, request: ArtifactRequest<'_>) -> Option<crate::ReviewRecord> {
        self.selected_entry(request, self.planning_access)
            .ok()?
            .review()
            .cloned()
    }

    #[implements("FR-202-AC-5")]
    fn module_origin(&self, request: ArtifactRequest<'_>) -> crate::ModuleOrigin {
        self.source(request).map_or_else(
            |_| request.identity.origin(),
            |source| {
                self.cache
                    .origin(source, request.identity.module.publisher())
            },
        )
    }

    #[implements("FR-200-AC-4", "FR-200-AC-7")]
    fn assignments(&self) -> Result<Vec<(CatalogSourceId, crate::RootAssignment)>> {
        self.cache
            .assignments(self.sources)
            .map_err(|_| metadata_missing())
    }

    #[implements("FR-203-AC-6", "FR-203-AC-8")]
    fn registration(&self, request: ArtifactRequest<'_>) -> Option<[u8; 32]> {
        crate::storage::registration(self.source(request).ok()?).ok()
    }

    #[implements("FR-060-AC-11", "FR-187-AC-2")]
    fn is_bundled(&self, request: ArtifactRequest<'_>) -> bool {
        self.source(request).is_ok_and(|source| {
            matches!(self.bundled_package(source, request), BesideIndex::File(_))
        })
    }

    #[implements("FR-116-AC-3")]
    fn release(
        &self,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<CatalogRelease> {
        self.selected_entry(request, access)?
            .release()
            .cloned()
            .ok_or_else(metadata_missing)
    }

    #[implements(
        "FR-061-AC-2",
        "FR-116-AC-3",
        "FR-116-AC-4",
        "FR-116-AC-7",
        "FR-187-AC-1"
    )]
    fn open(&self, request: ArtifactRequest<'_>, access: ArtifactAccess) -> Result<Box<dyn Read>> {
        let source = self.source(request)?;
        let missing = || artifact_missing(access);
        let local = matches!(source.location(), SourceLocation::Local { .. });
        let beside = if local {
            LocalArtifacts::new(self.sources)
                .package(request)
                .map_err(|_| missing())?
        } else {
            self.bundled_package(source, request)
        };
        match beside {
            BesideIndex::File(file) => return Ok(Box::new(file)),
            BesideIndex::Unusable => return Err(missing()),
            BesideIndex::Absent if access == ArtifactAccess::Offline => return Err(missing()),
            BesideIndex::Absent => {}
        }
        if local {
            let release = self.release(request, access)?;
            // Without a GitHub release, the directory of the index is the only place.
            release.packages.as_ref().ok_or_else(missing)?;
            return self.fetch(source, &release, request);
        }
        let entry = self.remote_entry(source, request, access)?;
        let release = entry.release().ok_or_else(metadata_missing)?;
        self.fetch(source, release, request)
    }
}
