// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local discovery, cache and activation contract fixtures.

#![allow(clippy::unwrap_used)]

use std::cell::Cell;
use std::fs;
use std::rc::Rc;

use ix_discovery::{
    ActivatedServerProvider, ActiveServer, Chart, ChartArtifact, ChartCache, ChartPackages,
    ChartPin, ChartRepository, ChartSource, ChartTag, Deployable, DeployableOrigin, DeployableRole,
    DeployableSelector, DeploymentMetadata, DiscoveredDeployable, DiscoveryError,
    DiscoveryErrorCode, DiscoveryMode, GhcrOrganization, Namespace, ProviderIdentity,
    PublicChartSource, chart_changes, pin_active_server, select_discovered,
};
use ix_marketplace::{
    ArtifactDigest, ArtifactIdentity, CatalogCache, CatalogError, CatalogErrorCode, CatalogFetcher,
    CatalogSource, CatalogSourceId, ContributionKind, ContributionOffer, ContributionSearchReport,
    InstallScope, LocalCatalogPath, Marketplace, MetadataOrigin, PublisherId, SearchMode,
    SearchRequest, SourceLocation, TargetPlatform,
};
use ix_trace_rs::trace;
use tempfile::tempdir;

const OLD: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn metadata() -> DeploymentMetadata {
    DeploymentMetadata {
        role: DeployableRole::Service,
        namespace: Namespace::from_annotation(Some(" platform ")).unwrap(),
        title: Some("Fixture".into()),
        category: None,
        tags: vec!["core".into()],
        source: None,
        entry: None,
    }
}

fn chart(org: &GhcrOrganization, repository: &str, digest: &str) -> Chart {
    Chart {
        pin: ChartPin {
            organization: org.clone(),
            repository: ChartRepository::try_new(repository).unwrap(),
            version: ChartTag::try_new("v1.2.3").unwrap(),
            digest: ArtifactDigest::try_new(digest).unwrap(),
        },
        metadata: metadata(),
    }
}

#[derive(Default)]
struct ChartFixture {
    reads: Cell<usize>,
    fails: Cell<bool>,
}

impl ChartSource for ChartFixture {
    fn discover(&self, organization: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        self.reads.set(self.reads.get() + 1);
        if self.fails.get() {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::FetchFailed,
                "fixture failure",
            ));
        }
        let digest = if self.reads.get() <= 2 { OLD } else { NEW };
        Ok(vec![chart(organization, "fixture/server", digest)])
    }
}

#[test]
#[trace("FR-091-AC-3", "FR-091-AC-4", "FR-054-AC-1")]
fn chart_snapshot_ttl_refresh_and_offline_are_org_bound() {
    let directory = tempdir().unwrap();
    let cache = ChartCache::new(directory.path());
    let source = ChartFixture::default();
    let org = GhcrOrganization::try_new("fixture").unwrap();
    let other = GhcrOrganization::try_new("another").unwrap();
    let load = |mode, now, organization| cache.load(&source, organization, mode, now);

    assert_eq!(
        load(DiscoveryMode::Offline, 100, &org).unwrap_err().code(),
        DiscoveryErrorCode::OfflineCacheMiss
    );
    assert_eq!(source.reads.get(), 0);
    let first = load(DiscoveryMode::CacheFirst, 100, &org).unwrap();
    assert_eq!(first.origin, MetadataOrigin::Fetched);
    assert_eq!(first.charts, vec![chart(&org, "fixture/server", OLD)]);
    let still_fresh = load(DiscoveryMode::CacheFirst, 3_699, &org).unwrap();
    assert_eq!(still_fresh.origin, MetadataOrigin::Cached);
    assert_eq!(still_fresh.charts, first.charts);
    assert_eq!(source.reads.get(), 1);
    let expired = load(DiscoveryMode::CacheFirst, 3_700, &org).unwrap();
    assert_eq!(expired.origin, MetadataOrigin::Fetched);
    assert_eq!(expired.charts, first.charts);
    assert_eq!(source.reads.get(), 2);
    let refreshed = load(DiscoveryMode::Refresh, 3_701, &org).unwrap();
    let updated = chart(&org, "fixture/server", NEW);
    assert_eq!(refreshed.origin, MetadataOrigin::Fetched);
    assert_eq!(refreshed.charts, std::slice::from_ref(&updated));
    assert_eq!(
        refreshed.changes,
        [ix_discovery::ChartChange {
            current: updated,
            previous: Some(chart(&org, "fixture/server", OLD).pin),
        }]
    );
    source.fails.set(true);
    assert_eq!(
        load(DiscoveryMode::Refresh, 3_702, &org)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::FetchFailed
    );

    let offline = load(DiscoveryMode::Offline, 90_000, &org).unwrap();
    assert_eq!(offline.age_seconds, 90_000 - 3_701);
    assert_eq!(offline.charts, refreshed.charts);
    assert_eq!(offline.origin, MetadataOrigin::Cached);
    assert_eq!(
        load(DiscoveryMode::Offline, 90_000, &other)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::OfflineCacheMiss
    );
    assert_eq!(source.reads.get(), 4);

    let path = directory.path().join("fixture.json");
    fs::copy(&path, directory.path().join("another.json")).unwrap();
    assert_eq!(
        load(DiscoveryMode::Offline, 90_000, &other)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::InvalidCache
    );
    assert_eq!(
        load(DiscoveryMode::Offline, 3_700, &org)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::InvalidCache
    );
    fs::write(path, "{\"schema_version\":1,\"unknown\":true}").unwrap();
    assert_eq!(
        load(DiscoveryMode::Offline, 90_000, &org)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::InvalidCache
    );
    assert_eq!(source.reads.get(), 4);
}

#[test]
#[trace("FR-091-AC-4", "FR-054-AC-1")]
fn refresh_changes_are_keyed_by_complete_repository_and_digest() {
    let org = GhcrOrganization::try_new("fixture").unwrap();
    let repository_a = chart(&org, "alpha/server", OLD);
    let repository_b = chart(&org, "beta/server", OLD);
    let updated = chart(&org, "beta/server", NEW);
    let added = chart(&org, "gamma/server", OLD);
    let changes = chart_changes(
        &[repository_a.clone(), repository_b.clone()],
        &[added.clone(), updated.clone(), repository_a],
    );
    assert_eq!(changes.len(), 2);
    let mut changes = changes.into_iter();
    let update = changes.next().unwrap();
    assert_eq!(update.current, updated);
    assert_eq!(update.previous, Some(repository_b.pin));
    let new = changes.next().unwrap();
    assert_eq!(new.current, added);
    assert_eq!(new.previous, None);
}

struct CatalogFixture {
    reads: Rc<Cell<usize>>,
}
impl CatalogFetcher for CatalogFixture {
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        self.reads.set(self.reads.get() + 1);
        let contents: &[u8] = if source.id().as_str() == "empty" {
            br#"{"schema_version":1,"publisher":"publisher","entries":[]}"#
        } else {
            include_bytes!("fixtures/servers.json")
        };
        Ok(contents.to_vec())
    }
}

fn marketplace_fixture(
    directory: &std::path::Path,
    names: &[&str],
) -> (Marketplace<CatalogFixture>, Rc<Cell<usize>>) {
    let sources = names.iter().map(|id| {
        CatalogSource::new(
            CatalogSourceId::try_new(id).unwrap(),
            PublisherId::try_new("publisher").unwrap(),
            SourceLocation::Local {
                path: LocalCatalogPath::try_new(&directory.join(id)).unwrap(),
            },
        )
    });
    let reads = Rc::new(Cell::new(0));
    let marketplace = Marketplace::try_new(
        sources,
        CatalogCache::new(directory),
        CatalogFixture {
            reads: reads.clone(),
        },
    )
    .unwrap();
    (marketplace, reads)
}

#[test]
#[trace("FR-092-AC-1")]
fn marketplace_lists_named_server_offers_with_exact_source_version_and_cache_origin() {
    let directory = tempdir().unwrap();
    let (marketplace, reads) = marketplace_fixture(directory.path(), &["secondary", "primary"]);
    let request = SearchRequest {
        query: Some("server"),
        source: None,
        mode: SearchMode::Offline,
        now: 30,
    };
    let cold = marketplace.search_servers(request).unwrap();
    assert_eq!(cold.offers(), &[]);
    assert_eq!(reads.get(), 0);
    assert_eq!(cold.failures().len(), 2);
    assert!(
        cold.failures()
            .iter()
            .all(|failure| failure.error.code() == CatalogErrorCode::OfflineCacheMiss)
    );

    let fresh = marketplace
        .search_servers(SearchRequest {
            mode: SearchMode::Refresh,
            ..request
        })
        .unwrap();
    assert!(fresh.failures().is_empty());
    assert_eq!(reads.get(), 2);
    let offers = fresh
        .offers()
        .iter()
        .map(|offer| {
            (
                offer.source.as_str(),
                offer.contribution.module.to_string(),
                offer.contribution.name.as_str(),
                offer.version.to_string(),
                offer.origin,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        offers,
        vec![
            (
                "primary",
                "publisher/toolkit".into(),
                "server",
                "2.0.0+build".into(),
                MetadataOrigin::Fetched
            ),
            (
                "primary",
                "publisher/toolkit".into(),
                "server",
                "1.0.0".into(),
                MetadataOrigin::Fetched
            ),
            (
                "secondary",
                "publisher/toolkit".into(),
                "server",
                "2.0.0+build".into(),
                MetadataOrigin::Fetched
            ),
            (
                "secondary",
                "publisher/toolkit".into(),
                "server",
                "1.0.0".into(),
                MetadataOrigin::Fetched
            ),
        ]
    );
    let cached = marketplace
        .search_servers(SearchRequest { now: 41, ..request })
        .unwrap();
    let expected = fresh
        .offers()
        .iter()
        .cloned()
        .map(|mut offer| {
            offer.origin = MetadataOrigin::Cached;
            offer.age_seconds = 11;
            offer
        })
        .collect::<Vec<_>>();
    assert_eq!(cached.offers(), expected);
    assert!(cached.failures().is_empty());
    assert_eq!(reads.get(), 2);
}

#[derive(Clone)]
struct ServerFixture {
    scope: InstallScope,
    artifact: ArtifactIdentity,
    offer: ContributionOffer,
    refusal: Option<DiscoveryErrorCode>,
    activation_calls: Rc<Cell<usize>>,
}

impl ServerFixture {
    fn new(directory: &std::path::Path) -> (Self, ContributionSearchReport) {
        let (marketplace, _) = marketplace_fixture(directory, &["primary"]);
        let servers = marketplace
            .search_servers(SearchRequest {
                query: None,
                source: None,
                mode: SearchMode::CacheFirst,
                now: 0,
            })
            .unwrap();
        let offer = servers.offers().first().unwrap().clone();
        let provider = Self {
            scope: InstallScope::user(directory).unwrap(),
            artifact: ArtifactIdentity {
                source: offer.source.clone(),
                module: offer.contribution.module.clone(),
                version: offer.version.clone(),
                platform: TargetPlatform::try_new("linux/x86_64").unwrap(),
                digest: ArtifactDigest::try_new(OLD).unwrap(),
            },
            offer,
            refusal: None,
            activation_calls: Rc::new(Cell::new(0)),
        };
        (provider, servers)
    }
}

impl ActivatedServerProvider for ServerFixture {
    type ReceiptLease = u64;

    fn active_server(
        &self,
        _scope: &InstallScope,
        _offer: &ContributionOffer,
    ) -> Result<ActiveServer<Self::ReceiptLease>, DiscoveryError> {
        self.activation_calls.set(self.activation_calls.get() + 1);
        if let Some(code) = self.refusal {
            return Err(DiscoveryError::new(code, "fixture activation refusal"));
        }
        Ok(ActiveServer {
            scope: self.scope.clone(),
            artifact: self.artifact.clone(),
            contribution: self.offer.contribution.clone(),
            metadata: metadata(),
            lease: 17,
        })
    }
}

#[test]
#[trace("FR-092-AC-2", "FR-054-AC-1")]
fn active_server_handoff_binds_the_exact_offer_scope_and_lease() {
    let directory = tempdir().unwrap();
    let (provider, _) = ServerFixture::new(directory.path());
    let server = pin_active_server(&provider, &provider.scope, &provider.offer).unwrap();
    assert_eq!(server.lease(), &17);
    assert_eq!(
        server.deployable().origin,
        DeployableOrigin::Marketplace {
            artifact: provider.artifact.clone(),
            contribution: provider.offer.contribution.clone(),
            scope: provider.scope.clone(),
        }
    );

    let org = GhcrOrganization::try_new("fixture").unwrap();
    assert_eq!(
        server.deployable().metadata,
        chart(&org, "alpha/server", OLD).metadata
    );
    let check_refusal = |candidate: &ServerFixture, code| {
        let Err(error) = pin_active_server(candidate, &provider.scope, &provider.offer) else {
            unreachable!("mismatching activation returned a lease");
        };
        assert_eq!(error.code(), code);
    };
    for code in [
        DiscoveryErrorCode::Inactive,
        DiscoveryErrorCode::ActivationMismatch,
    ] {
        check_refusal(
            &ServerFixture {
                refusal: Some(code),
                ..provider.clone()
            },
            code,
        );
    }
    let wrong_scope = InstallScope::project(directory.path(), directory.path()).unwrap();
    check_refusal(
        &ServerFixture {
            scope: wrong_scope,
            ..provider.clone()
        },
        DiscoveryErrorCode::ActivationMismatch,
    );
    let mut wrong_version = provider.clone();
    wrong_version.artifact.version.major += 1;
    check_refusal(&wrong_version, DiscoveryErrorCode::ActivationMismatch);
    let mut wrong_source = provider.clone();
    wrong_source.artifact.source = CatalogSourceId::try_new("another").unwrap();
    check_refusal(&wrong_source, DiscoveryErrorCode::ActivationMismatch);
    let mut wrong_contribution = provider.clone();
    wrong_contribution.offer.contribution.name = "another".to_owned();
    check_refusal(&wrong_contribution, DiscoveryErrorCode::ActivationMismatch);
}

#[test]
#[trace("FR-092-AC-3", "FR-054-AC-1")]
fn qualified_selection_distinguishes_same_named_charts_and_marketplace_servers() {
    let directory = tempdir().unwrap();
    let (provider, servers) = ServerFixture::new(directory.path());
    let org = GhcrOrganization::try_new("fixture").unwrap();
    let chart_a = chart(&org, "alpha/server", OLD);
    let chart_b = chart(&org, "beta/server", OLD);
    let mut charts = [chart_a.clone(), chart_b.clone()];
    let dispatch_calls = Cell::new(0);
    let dispatch = |deployable: &Deployable| {
        dispatch_calls.set(dispatch_calls.get() + 1);
        Ok::<_, DiscoveryError>(deployable.clone())
    };
    let attempt = |charts: &[Chart], selector: DeployableSelector<'_>| match select_discovered(
        charts, &servers, selector,
    )? {
        DiscoveredDeployable::Chart(chart) => dispatch(&Deployable::from(chart.clone())),
        DiscoveredDeployable::Server(offer) => {
            let pinned = pin_active_server(&provider, &provider.scope, offer)?;
            assert_eq!(pinned.lease(), &17);
            dispatch(pinned.deployable())
        }
    };
    assert_eq!(
        attempt(
            std::slice::from_ref(&chart_a),
            DeployableSelector::Name("server")
        )
        .unwrap_err()
        .code(),
        DiscoveryErrorCode::Ambiguous
    );
    for reverse in [false, true] {
        if reverse {
            charts.reverse();
        }
        assert_eq!(
            attempt(&charts, DeployableSelector::Name("server"))
                .unwrap_err()
                .code(),
            DiscoveryErrorCode::Ambiguous
        );
        assert_eq!(
            attempt(&charts, DeployableSelector::Name("missing"))
                .unwrap_err()
                .code(),
            DiscoveryErrorCode::Missing
        );
    }
    assert_eq!(provider.activation_calls.get(), 0);
    assert_eq!(dispatch_calls.get(), 0);
    let qualified = ProviderIdentity::from(&provider.offer);
    let exact = DeployableSelector::MarketplaceRelease {
        source: &provider.offer.source,
        contribution: &provider.offer.contribution,
        version: &provider.offer.version,
    };
    assert_eq!(
        attempt(&charts, exact).unwrap().origin.provider(),
        qualified
    );
    for chart in [chart_a, chart_b] {
        let qualified = ProviderIdentity::from(&chart.pin);
        let selected = attempt(&charts, DeployableSelector::Provider(&qualified)).unwrap();
        assert_eq!(selected, chart.into());
    }
    assert_eq!(provider.activation_calls.get(), 1);
    assert_eq!(dispatch_calls.get(), 3);
}

#[test]
#[trace("FR-092-AC-3")]
fn marketplace_selection_requires_visible_source_and_exact_release_for_multiple_versions() {
    let directory = tempdir().unwrap();
    let (marketplace, _) = marketplace_fixture(directory.path(), &["primary", "uncached"]);
    let primary = CatalogSourceId::try_new("primary").unwrap();
    let request = SearchRequest {
        query: None,
        source: None,
        mode: SearchMode::Offline,
        now: 0,
    };
    marketplace
        .search_servers(SearchRequest {
            source: Some(&primary),
            mode: SearchMode::Refresh,
            ..request
        })
        .unwrap();
    let servers = marketplace.search_servers(request).unwrap();
    assert_eq!(servers.failures().len(), 1);
    assert_eq!(servers.offers().len(), 2);
    assert_eq!(
        select_discovered(&[], &servers, DeployableSelector::Name("server"))
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::IncompleteCatalog
    );
    let offer = servers.offers().first().unwrap();
    let qualified = offer.into();
    assert_eq!(
        select_discovered(&[], &servers, DeployableSelector::Provider(&qualified))
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::Ambiguous
    );
    let selector = DeployableSelector::MarketplaceRelease {
        source: &offer.source,
        contribution: &offer.contribution,
        version: &offer.version,
    };
    let DiscoveredDeployable::Server(selected) =
        select_discovered(&[], &servers, selector).unwrap()
    else {
        unreachable!("a marketplace release cannot select a chart");
    };
    assert_eq!(selected, offer);
    let unavailable = DeployableSelector::MarketplaceRelease {
        source: &servers.failures().first().unwrap().source,
        contribution: &offer.contribution,
        version: &offer.version,
    };
    assert_eq!(
        select_discovered(&[], &servers, unavailable)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::IncompleteCatalog
    );
}

#[test]
#[trace("FR-092-AC-3", "FR-054-AC-1")]
fn a_source_or_text_filter_cannot_hide_a_short_name_collision() {
    let directory = tempdir().unwrap();
    let (marketplace, _) = marketplace_fixture(directory.path(), &["empty", "primary"]);
    let request = SearchRequest {
        query: None,
        source: None,
        mode: SearchMode::CacheFirst,
        now: 0,
    };
    let org = GhcrOrganization::try_new("fixture").unwrap();
    let chart = chart(&org, "alpha/server", OLD);
    let charts = std::slice::from_ref(&chart);
    let selector = DeployableSelector::Name("server");
    let complete = marketplace.search_servers(request).unwrap();
    assert_eq!(
        select_discovered(charts, &complete, selector)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::Ambiguous
    );
    let elements = marketplace.search_elements(request).unwrap();
    assert_ne!(elements.offers(), []);
    for (report, kind) in [
        (&complete, ContributionKind::Server),
        (&elements, ContributionKind::Element),
    ] {
        assert_eq!(report.kind(), kind);
        let offered = |offer: &ContributionOffer| offer.contribution.kind;
        assert!(
            report
                .offers()
                .iter()
                .map(offered)
                .all(|offer| kind == offer.into())
        );
    }
    assert_eq!(
        select_discovered(charts, &elements, selector)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::InvalidMetadata
    );
    let offer = complete.offers().first().unwrap();
    let exact = DeployableSelector::MarketplaceRelease {
        source: &offer.source,
        contribution: &offer.contribution,
        version: &offer.version,
    };
    let empty = CatalogSourceId::try_new("empty").unwrap();
    for filtered in [
        SearchRequest {
            source: Some(&empty),
            ..request
        },
        SearchRequest {
            query: Some("no-such-server"),
            ..request
        },
    ] {
        let report = marketplace.search_servers(filtered).unwrap();
        assert_eq!(report.offers(), &[]);
        assert!(report.failures().is_empty());
        assert_eq!(
            select_discovered(charts, &report, selector)
                .unwrap_err()
                .code(),
            DiscoveryErrorCode::IncompleteCatalog
        );
        assert_eq!(
            select_discovered(charts, &report, exact)
                .unwrap_err()
                .code(),
            DiscoveryErrorCode::IncompleteCatalog
        );
        let chart_selector = ProviderIdentity::from(&chart.pin);
        let selected = select_discovered(
            charts,
            &report,
            DeployableSelector::Provider(&chart_selector),
        )
        .unwrap();
        assert_eq!(selected.provider(), chart_selector);
    }
    let scoped = marketplace
        .search_servers(SearchRequest {
            source: Some(&offer.source),
            ..request
        })
        .unwrap();
    let DiscoveredDeployable::Server(selected) = select_discovered(charts, &scoped, exact).unwrap()
    else {
        unreachable!("an exact marketplace release must select a server");
    };
    assert_eq!(selected.source, offer.source);
    assert_eq!(selected.contribution, offer.contribution);
    assert_eq!(selected.version, offer.version);
    assert_eq!(selected.origin, MetadataOrigin::Cached);
}

fn sha256(bytes: &[u8]) -> ArtifactDigest {
    use std::fmt::Write as _;
    let mut value = "sha256:".to_owned();
    for byte in aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref() {
        write!(value, "{byte:02x}").unwrap();
    }
    ArtifactDigest::try_new(&value).unwrap()
}

fn oci_manifest(package: &[u8]) -> Vec<u8> {
    format!(
        r#"{{"schemaVersion":2,"config":{{"mediaType":"application/vnd.cncf.helm.config.v1+json"}},"layers":[{{"mediaType":"application/vnd.cncf.helm.chart.content.v1.tar+gzip","digest":"{}","size":{}}}],"annotations":{{"org.agent-ix.deployable":"service","org.agent-ix.namespace":"auth"}}}}"#,
        sha256(package).as_str(),
        package.len()
    )
    .into_bytes()
}

/// A public registry whose tag and stored packages can change independently.
struct Registry {
    tagged: Vec<u8>,
    stored: Vec<Vec<u8>>,
    refusal: Option<DiscoveryErrorCode>,
    calls: Cell<usize>,
}

impl Registry {
    fn call(&self) -> Result<(), DiscoveryError> {
        self.calls.set(self.calls.get() + 1);
        match self.refusal {
            Some(code) => Err(DiscoveryError::new(code, "fixture refusal")),
            None => Ok(()),
        }
    }
}

impl PublicChartSource for Registry {
    fn public_chart(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        self.call()?;
        let digest = sha256(&oci_manifest(&self.tagged));
        let mut chart = chart(organization, repository.as_str(), digest.as_str());
        chart.metadata.namespace = Namespace::try_new("unverified")?;
        Ok(chart)
    }

    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        self.call()?;
        let package = self
            .stored
            .iter()
            .find(|package| sha256(&oci_manifest(package)) == pin.digest)
            .unwrap_or(&self.tagged);
        ChartArtifact::verify(pin, oci_manifest(package), package.clone())
    }
}

#[test]
#[trace("FR-107-AC-2", "FR-114-AC-1", "FR-114-AC-2", "FR-054-AC-1")]
fn stored_packages_keep_the_selected_pin_after_a_tag_change_and_offline() {
    let directory = tempdir().unwrap();
    let store = ChartPackages::new(directory.path().join("charts"));
    let org = GhcrOrganization::try_new("fixture").unwrap();
    let repository = ChartRepository::try_new("charts/demo").unwrap();
    let miss = store.select(None, &org, &repository).unwrap_err();
    assert_eq!(miss.code(), DiscoveryErrorCode::OfflineCacheMiss);

    let mut registry = Registry {
        tagged: b"first".to_vec(),
        stored: vec![b"first".to_vec()],
        refusal: Some(DiscoveryErrorCode::Authentication),
        calls: Cell::new(0),
    };
    let private = store
        .select(Some(&registry), &org, &repository)
        .unwrap_err();
    assert_eq!(private.code(), DiscoveryErrorCode::Authentication);
    assert!(!directory.path().join("charts").exists());

    registry.refusal = None;
    let first = store.select(Some(&registry), &org, &repository).unwrap();
    assert_eq!(fs::read(&first.package).unwrap(), b"first");
    // The namespace comes from the verified manifest, not from the unverified selection.
    assert_eq!(first.chart.metadata.namespace.as_str(), "auth");

    registry.tagged = b"second".to_vec();
    registry.calls.set(0);
    let offline = store.select(None, &org, &repository).unwrap();
    assert_eq!(offline.chart, first.chart);
    let pinned = store
        .package(Some(&registry), first.chart.pin.clone())
        .unwrap();
    assert_eq!(fs::read(&pinned.package).unwrap(), b"first");
    assert_eq!(registry.calls.get(), 0);

    fs::write(&first.package, b"altered").unwrap();
    assert_eq!(
        store.select(None, &org, &repository).unwrap_err().code(),
        DiscoveryErrorCode::InvalidCache
    );
    registry.stored.clear();
    assert_eq!(
        store
            .package(Some(&registry), first.chart.pin)
            .unwrap_err()
            .code(),
        DiscoveryErrorCode::InvalidMetadata
    );
    assert_eq!(fs::read(&first.package).unwrap(), b"altered");
}

#[cfg(unix)]
#[test]
#[trace("FR-091-AC-5")]
fn caches_create_private_directories_and_keep_existing_modes() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const FIXTURE: &str = "IX_FIXTURE_CACHE_ROOT";
    const NAME: &str = "caches_create_private_directories_and_keep_existing_modes";
    if let Some(root) = std::env::var_os(FIXTURE) {
        let cache = PathBuf::from(root).join("cache/deployments");
        let org = GhcrOrganization::try_new("fixture").unwrap();
        ChartCache::new(cache.join("metadata"))
            .load(&ChartFixture::default(), &org, DiscoveryMode::Refresh, 1)
            .unwrap();
        let registry = Registry {
            tagged: b"first".to_vec(),
            stored: vec![],
            refusal: None,
            calls: Cell::new(0),
        };
        let repository = ChartRepository::try_new("charts/demo").unwrap();
        ChartPackages::new(cache.join("charts"))
            .select(Some(&registry), &org, &repository)
            .unwrap();
        return;
    }
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let directory = tempdir().unwrap();
    let existing = directory.path().join("existing");
    fs::create_dir(&existing).unwrap();
    fs::set_permissions(&existing, fs::Permissions::from_mode(0o775)).unwrap();
    for (root, expected) in [
        (directory.path().join("fresh/config"), 0o700),
        (existing, 0o775),
    ] {
        // The umask belongs to the process, so the cache runs in one of its own.
        let output = Command::new("/bin/sh")
            .args(["-c", "umask 0002; exec \"$@\"", "sh"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env(FIXTURE, &root)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{text}"
        );
        assert_eq!(mode(&root), expected);
        let mut pending = vec![root.join("cache")];
        let mut created = 0;
        while let Some(path) = pending.pop() {
            assert_eq!(mode(&path), 0o700, "{}", path.display());
            created += 1;
            pending.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| path.is_dir()),
            );
        }
        assert!(created >= 6, "both caches were written");
    }
    assert_eq!(mode(&directory.path().join("fresh")), 0o700);
}
