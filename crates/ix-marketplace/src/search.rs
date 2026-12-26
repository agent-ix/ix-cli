// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cache-first marketplace search and exact module selection (FR-073).

use std::collections::BTreeMap;

use ix_module::manifest::ContributionKind as Offered;
use ix_trace_rs::implements;
use semver::Version;
use serde::Serialize;

use crate::index::newest_first;
use crate::resolve;
use crate::storage::Snapshot;
use crate::{
    CatalogCache, CatalogError, CatalogErrorCode, CatalogFetcher, CatalogIndex, CatalogSource,
    CatalogSourceId, ContributionKind, ContributionRef, ModuleId, ModuleName, PublisherId,
    Resolution, ResolutionRequest, SourceLocation,
};

/// Controls whether search can obtain a new catalog snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchMode {
    /// Use the last validated snapshot, fetching a missing source.
    CacheFirst,
    /// Use cached metadata only, with no access to catalog sources.
    Offline,
    /// Obtain and validate a new snapshot for each selected source.
    Refresh,
}

/// Source scope, filter, fetch policy and invocation time for one search.
#[derive(Clone, Copy, Debug)]
pub struct SearchRequest<'a> {
    /// Optional case-insensitive substring of a name or qualified name.
    pub query: Option<&'a str>,
    /// Optional exact source ID to search.
    pub source: Option<&'a CatalogSourceId>,
    /// When to fetch the registered catalog locators.
    pub mode: SearchMode,
    /// Invocation time in Unix epoch seconds, used for snapshot age.
    pub now: u64,
}

/// Whether a discovery row came from a new fetch or a previous snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataOrigin {
    /// The current search fetched and validated this catalog.
    Fetched,
    /// A previous refresh or search fetched and validated this catalog.
    Cached,
    /// The distribution of `ix` carries this part of the official catalog.
    Bundled,
}

impl MetadataOrigin {
    /// The published spelling of this origin.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fetched => "fetched",
            Self::Cached => "cached",
            Self::Bundled => "bundled",
        }
    }
}

/// Marketplace metadata for one advertised module version.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CatalogRow {
    /// Registered catalog source ID.
    pub source: CatalogSourceId,
    /// Relation of the publisher to the distribution.
    pub party: crate::ModuleOrigin,
    /// Recorded review, if the source provides one.
    pub review: Option<crate::ReviewRecord>,
    /// Qualified publisher name.
    pub publisher: PublisherId,
    /// Unqualified module name.
    pub name: ModuleName,
    /// Complete version advertised by the index.
    pub version: Version,
    /// Types of contributions advertised by this version.
    pub contributions: Vec<ContributionKind>,
    /// Search provenance, independent of installation authority.
    pub origin: MetadataOrigin,
    /// Seconds elapsed since the snapshot was fetched.
    pub age_seconds: u64,
}

/// A current search could not read a selected source.
#[derive(Debug)]
pub struct SearchFailure {
    /// The selected source that produced the failure.
    pub source: CatalogSourceId,
    /// Source-specific diagnostic.
    pub error: CatalogError,
}

/// Ordered discovery rows plus any selected sources that produced no snapshot.
#[derive(Debug)]
pub struct SearchReport {
    /// Matching module versions in canonical order.
    pub rows: Vec<CatalogRow>,
    /// Failures in source-ID order, including in a partial search.
    pub failures: Vec<SearchFailure>,
    /// Sources without a published index, which are no failure unless the search names them.
    pub skipped: Vec<CatalogSourceId>,
}

/// An advertised named contribution for one exact module release.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ContributionOffer {
    /// Registered catalog source ID.
    pub source: CatalogSourceId,
    /// Qualified module and named contribution.
    pub contribution: ContributionRef,
    /// Full version as advertised by the index.
    pub version: Version,
    /// Snapshot provenance, independent of installation or activation.
    pub origin: MetadataOrigin,
    /// Age of the validated snapshot in seconds.
    pub age_seconds: u64,
}

/// Named offers of one contribution kind and any source-specific discovery failures.
#[derive(Debug)]
pub struct ContributionSearchReport {
    kind: ContributionKind,
    offers: Vec<ContributionOffer>,
    failures: Vec<SearchFailure>,
    skipped: Vec<CatalogSourceId>,
    source: Option<CatalogSourceId>,
    has_query: bool,
}

impl ContributionSearchReport {
    /// Returns the contribution kind that was searched.
    #[must_use]
    pub const fn kind(&self) -> ContributionKind {
        self.kind
    }

    /// Returns offers in qualified provider order, newest release first per provider.
    #[must_use]
    pub fn offers(&self) -> &[ContributionOffer] {
        &self.offers
    }

    /// Returns unavailable sources in source-ID order.
    #[must_use]
    pub fn failures(&self) -> &[SearchFailure] {
        &self.failures
    }

    /// Returns sources without a published index, in source-ID order.
    #[must_use]
    pub fn skipped(&self) -> &[CatalogSourceId] {
        &self.skipped
    }

    /// Reports whether selection has a complete view for the given source.
    ///
    /// Passing no source requires coverage of every source registered in the marketplace.
    /// A text-filtered search cannot establish coverage.
    #[must_use]
    #[implements("FR-092-AC-3")]
    pub fn covers(&self, required_source: Option<&CatalogSourceId>) -> bool {
        !self.has_query
            && self
                .source
                .as_ref()
                .is_none_or(|selected| Some(selected) == required_source)
            && self
                .failures
                .iter()
                .all(|failure| required_source.is_some_and(|source| source != &failure.source))
            && self
                .skipped
                .iter()
                .all(|skipped| required_source != Some(skipped))
    }
}

/// Catalog search over immutable operator registrations and a selected cache directory.
pub struct Marketplace<F> {
    sources: BTreeMap<CatalogSourceId, CatalogSource>,
    cache: CatalogCache,
    fetcher: F,
}

impl<F: CatalogFetcher> Marketplace<F> {
    /// Creates a marketplace using the supplied source registrations and fetcher.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` if any source ID appears more than once.
    #[implements("FR-072-AC-1")]
    pub fn try_new(
        sources: impl IntoIterator<Item = CatalogSource>,
        cache: CatalogCache,
        fetcher: F,
    ) -> Result<Self, CatalogError> {
        let mut registered = BTreeMap::new();
        for source in sources {
            let id = source.id().clone();
            if let std::collections::btree_map::Entry::Vacant(slot) = registered.entry(id.clone()) {
                slot.insert(source);
            } else {
                return Err(CatalogError::new(
                    CatalogErrorCode::SourceInvalid,
                    "duplicate catalog source ID",
                )
                .with_context("source", id.as_str()));
            }
        }
        Ok(Self {
            sources: registered,
            cache,
            fetcher,
        })
    }

    /// Resolves exact artifacts for one scope using all registrations of this marketplace.
    ///
    /// Catalog access follows the requested fetch mode. This operation never opens artifact bytes
    /// or publishes install state.
    ///
    /// # Errors
    /// Returns a catalog diagnostic for an incomplete view or a resolution diagnostic if no
    /// complete compatible closure can be selected.
    #[implements("FR-085-AC-2", "FR-085-AC-3")]
    pub fn resolve(
        &self,
        request: ResolutionRequest<'_>,
        mode: SearchMode,
        now: u64,
    ) -> Result<Resolution, CatalogError> {
        request.validate()?;
        let mut snapshots = Vec::new();
        let mut skipped = Vec::new();
        for source in self.sources.values() {
            let named = request
                .roots
                .iter()
                .any(|root| root.source.as_ref() == Some(source.id()))
                || request.pins.iter().any(|pin| pin.source == *source.id());
            match self.snapshot(source, mode, now) {
                Ok((snapshot, _)) => snapshots.push(snapshot),
                Err(error) if !named && self.is_unpublished(source, &error) => {
                    skipped.push(source.id().clone());
                }
                Err(error) => return Err(error.with_context("source", source.id().as_str())),
            }
        }
        let mut resolution = resolve::resolve(request, &snapshots).map_err(|error| {
            if !skipped.is_empty() && error.code() == CatalogErrorCode::ModuleMissing {
                error.with_context("reason", "the official catalog has no published index")
            } else {
                error
            }
        })?;
        resolution.skipped = skipped;
        Ok(resolution)
    }

    /// Returns matching rows and source diagnostics under the requested fetch policy.
    ///
    /// # Errors
    /// Returns `catalog_source_unknown` if the requested source ID is unregistered.
    /// Fetch, cache and publisher failures appear in the returned report.
    #[implements("FR-073-AC-1", "FR-073-AC-3")]
    #[implements("FR-202-AC-1", "FR-202-AC-3", "FR-202-AC-4")]
    pub fn search(&self, request: SearchRequest<'_>) -> Result<SearchReport, CatalogError> {
        let mut rows = Vec::new();
        let query = request.query.map(str::to_ascii_lowercase);
        let (failures, skipped) = self.visit_sources(request, |source, snapshot, origin| {
            for (publisher, entry) in snapshot.index.published_entries() {
                if let Ok(module) = ModuleId::try_new(publisher.as_str(), entry.name().as_str())
                    && crate::withdrawal::withdrawn(&snapshot.index, &module, entry.version())
                {
                    continue;
                }
                if let Some(query) = &query
                    && !entry.name().as_str().contains(query)
                    && !format!("{publisher}/{}", entry.name()).contains(query)
                {
                    continue;
                }
                rows.push(CatalogRow {
                    source: source.id().clone(),
                    party: crate::ModuleOrigin::classify(source.id(), publisher.as_str()),
                    review: entry.review().cloned(),
                    publisher: publisher.clone(),
                    name: entry.name().clone(),
                    version: entry.version().clone(),
                    contributions: entry.contributions().to_vec(),
                    origin,
                    age_seconds: request.now.saturating_sub(snapshot.fetched_at),
                });
            }
        })?;
        rows.sort_unstable_by(|left, right| {
            (&left.name, &left.publisher, &left.source)
                .cmp(&(&right.name, &right.publisher, &right.source))
                .then_with(|| newest_first(&left.version, &right.version))
        });
        Ok(SearchReport {
            rows,
            failures,
            skipped,
        })
    }

    /// Lists named server offers without reading any artifact or activation state.
    ///
    /// The optional query matches the server name or its qualified module.
    ///
    /// # Errors
    /// Returns an unknown-source diagnostic for an unregistered source. Source-specific
    /// cache and fetch failures are reported with the offers.
    #[implements("FR-092-AC-1")]
    pub fn search_servers(
        &self,
        request: SearchRequest<'_>,
    ) -> Result<ContributionSearchReport, CatalogError> {
        self.search_offers(Offered::Server, request)
    }

    /// Lists named element offers without reading any artifact or activation state.
    ///
    /// The optional query matches the element name or its qualified module.
    ///
    /// # Errors
    /// Returns an unknown-source diagnostic for an unregistered source. Source-specific
    /// cache and fetch failures are reported with the offers.
    #[implements("FR-145-AC-4", "FR-145-AC-5")]
    pub fn search_elements(
        &self,
        request: SearchRequest<'_>,
    ) -> Result<ContributionSearchReport, CatalogError> {
        self.search_offers(Offered::Element, request)
    }

    /// Lists the named offers of one contribution kind.
    #[implements("FR-202-AC-1")]
    fn search_offers(
        &self,
        offered: Offered,
        request: SearchRequest<'_>,
    ) -> Result<ContributionSearchReport, CatalogError> {
        let kind = ContributionKind::from(offered);
        let mut offers = Vec::new();
        let query = request.query.map(str::to_ascii_lowercase);
        let (failures, skipped) = self.visit_sources(request, |source, snapshot, origin| {
            for (publisher, entry) in snapshot.index.published_entries() {
                let Some(release) = entry.release() else {
                    continue;
                };
                let Ok(module) = ModuleId::try_new(publisher.as_str(), entry.name().as_str())
                else {
                    continue;
                };
                if crate::withdrawal::withdrawn(&snapshot.index, &module, entry.version()) {
                    continue;
                }
                for declaration in &release.contributions {
                    if declaration.key.kind != kind
                        || query.as_ref().is_some_and(|query| {
                            !declaration.key.name.as_str().contains(query)
                                && !module.to_string().contains(query)
                        })
                    {
                        continue;
                    }
                    offers.push(ContributionOffer {
                        source: source.id().clone(),
                        contribution: ContributionRef {
                            module: module.clone(),
                            kind: offered,
                            name: declaration.key.name.as_str().to_owned(),
                        },
                        version: entry.version().clone(),
                        origin,
                        age_seconds: request.now.saturating_sub(snapshot.fetched_at),
                    });
                }
            }
        })?;
        offers.sort_unstable_by(|left, right| {
            (&left.source, &left.contribution)
                .cmp(&(&right.source, &right.contribution))
                .then_with(|| newest_first(&left.version, &right.version))
        });
        Ok(ContributionSearchReport {
            kind,
            offers,
            failures,
            skipped,
            source: request.source.cloned(),
            has_query: request.query.is_some(),
        })
    }

    /// Finds versions for one exact module after refusing ambiguity or incomplete results.
    ///
    /// Interprets `selector` as `name` or `publisher/name`. Applies the source and
    /// fetch mode from `request` to the entire exact selection.
    ///
    /// # Errors
    /// Returns the stable selection, ambiguity, conflict, or source failure code.
    #[implements("FR-073-AC-3")]
    pub fn select(
        &self,
        selector: &str,
        source: Option<&CatalogSourceId>,
        mode: SearchMode,
        now: u64,
    ) -> Result<Vec<CatalogRow>, CatalogError> {
        let (publisher, name) = match selector.split_once('/') {
            Some((publisher, name)) => (
                Some(PublisherId::try_new(publisher).map_err(|_| invalid_selector())?),
                name,
            ),
            None => (None, selector),
        };
        let name = ModuleName::try_new(name)?;
        let report = self.search(SearchRequest {
            query: Some(name.as_str()),
            source,
            mode,
            now,
        })?;
        if let Some(failure) = report.failures.into_iter().next() {
            return Err(failure.error);
        }
        let matches: Vec<CatalogRow> = report
            .rows
            .into_iter()
            .filter(|row| {
                row.name == name
                    && publisher
                        .as_ref()
                        .is_none_or(|publisher| row.publisher == *publisher)
            })
            .collect();
        let Some(first) = matches.first() else {
            return Err(CatalogError::new(
                CatalogErrorCode::ModuleMissing,
                "module is absent from the selected catalogs",
            ));
        };
        if matches.iter().any(|row| row.publisher != first.publisher) {
            return Err(CatalogError::new(
                CatalogErrorCode::ModuleAmbiguous,
                "module name matches multiple publishers",
            ));
        }
        if matches.iter().any(|row| row.source != first.source) {
            return Err(CatalogError::new(
                CatalogErrorCode::ResolutionConflict,
                "qualified module is listed by multiple sources",
            ));
        }
        Ok(matches)
    }

    fn visit_sources(
        &self,
        request: SearchRequest<'_>,
        mut visit: impl FnMut(&CatalogSource, Snapshot, MetadataOrigin),
    ) -> Result<(Vec<SearchFailure>, Vec<CatalogSourceId>), CatalogError> {
        let mut failures = Vec::new();
        let mut skipped = Vec::new();
        let mut collect =
            |source: &CatalogSource| match self.snapshot(source, request.mode, request.now) {
                Ok((snapshot, origin)) => visit(source, snapshot, origin),
                Err(error) if request.source.is_none() && self.is_unpublished(source, &error) => {
                    skipped.push(source.id().clone());
                }
                Err(error) => failures.push(SearchFailure {
                    source: source.id().clone(),
                    error: error.with_context("source", source.id().as_str()),
                }),
            };
        if let Some(id) = request.source {
            let source = self.sources.get(id).ok_or_else(|| {
                CatalogError::new(CatalogErrorCode::SourceUnknown, "unknown catalog source")
                    .with_context("source", id.as_str())
            })?;
            collect(source);
        } else {
            for source in self.sources.values() {
                collect(source);
            }
        }
        Ok((failures, skipped))
    }

    /// Whether the official catalog has nothing to read yet, which is no failure (FR-186).
    #[implements("FR-186-AC-3")]
    fn is_unpublished(&self, source: &CatalogSource, error: &CatalogError) -> bool {
        matches!(source.location(), SourceLocation::Official { .. })
            && match error.code() {
                CatalogErrorCode::OfflineCacheMiss => true,
                CatalogErrorCode::SourceUnpublished => {
                    matches!(self.cache.read(source), Ok(None))
                }
                _ => false,
            }
    }

    #[implements("FR-073-AC-1", "FR-073-AC-2", "FR-073-AC-4")]
    fn snapshot(
        &self,
        source: &CatalogSource,
        mode: SearchMode,
        now: u64,
    ) -> Result<(Snapshot, MetadataOrigin), CatalogError> {
        if mode != SearchMode::Refresh
            && let Some(snapshot) = self.cache.read(source)?
        {
            return Ok((snapshot, MetadataOrigin::Cached));
        }
        let missing = if mode == SearchMode::Offline {
            CatalogError::new(
                CatalogErrorCode::OfflineCacheMiss,
                "catalog source has no matching cached snapshot",
            )
        } else {
            match self.fetch_snapshot(source, now) {
                Ok(mut snapshot) => {
                    self.cache.publish(&mut snapshot)?;
                    return Ok((snapshot, MetadataOrigin::Fetched));
                }
                Err(error) => error,
            }
        };
        self.bundled_snapshot(source, &missing, now)?
            .map(|snapshot| (snapshot, MetadataOrigin::Bundled))
            .ok_or(missing)
    }

    /// The bundled catalog, where neither the network nor the cache supplies an index.
    #[implements("FR-186-AC-6", "FR-187-AC-1")]
    fn bundled_snapshot(
        &self,
        source: &CatalogSource,
        missing: &CatalogError,
        now: u64,
    ) -> Result<Option<Snapshot>, CatalogError> {
        let replaced = matches!(
            missing.code(),
            CatalogErrorCode::OfflineCacheMiss
                | CatalogErrorCode::SourceUnpublished
                | CatalogErrorCode::FetchFailed
                | CatalogErrorCode::FetchTimedOut
        );
        if !replaced || !matches!(self.cache.read(source), Ok(None)) {
            return Ok(None);
        }
        let bundled = self.cache.bundled(source)?;
        Ok(bundled.map(|(_, index)| Snapshot::new(source, now, index)))
    }

    #[implements("FR-072-AC-1", "FR-073-AC-2")]
    fn fetch_snapshot(&self, source: &CatalogSource, now: u64) -> Result<Snapshot, CatalogError> {
        let bytes = self.fetcher.fetch(source)?;
        let index = CatalogIndex::decode(&bytes)?;
        index.permitted_by(source)?;
        Ok(Snapshot::new(source, now, index))
    }
}

fn invalid_selector() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::SelectionInvalid,
        "invalid exact marketplace module selection",
    )
}
