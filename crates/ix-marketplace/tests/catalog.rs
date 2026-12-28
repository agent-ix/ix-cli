// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Public marketplace catalog contracts exercised with fixture indexes (FR-072–FR-074).

#![allow(clippy::indexing_slicing, clippy::unwrap_used)]

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::thread;

use ix_marketplace::{
    ArtifactDigest, ArtifactIdentity, CatalogCache, CatalogEntry, CatalogError, CatalogErrorCode,
    CatalogFetcher, CatalogIndex, CatalogSource, CatalogSourceId, CatalogSources, ContributionKind,
    GitRevision, HttpsEndpoint, INDEX_FILENAME, LocalCatalogPath, MAX_INDEX_BYTES, Marketplace,
    MetadataOrigin, ModuleId, ModuleName, ModuleOrigin, NativeFetcher, PackageRelease, PublisherId,
    RootAssignment, SearchMode, SearchReport, SearchRequest, SourceLocation, TargetPlatform,
    write_index,
};
use ix_trace_rs::trace;
use serde_json::json;
use tempfile::tempdir;

const ALPHA: &[u8] = include_bytes!("fixtures/alpha.json");
const BETA: &[u8] = include_bytes!("fixtures/beta.json");

fn id(value: &str) -> CatalogSourceId {
    CatalogSourceId::try_new(value).unwrap()
}

#[trace("FR-072-AC-4")]
#[test]
fn concurrent_registrations_merge_their_independent_source_ids() {
    let root = tempdir().unwrap();
    let store = CatalogSources::new(root.path());
    let first = https("alpha", "alpha", "https://alpha.example.test/");
    let second = https("beta", "beta", "https://beta.example.test/");
    let start = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        let left = scope.spawn(|| {
            start.wait();
            store.add(first)
        });
        let right = scope.spawn(|| {
            start.wait();
            store.add(second)
        });
        left.join().unwrap().unwrap();
        right.join().unwrap().unwrap();
    });
    let sources = store.list().unwrap();
    assert_eq!(
        sources
            .iter()
            .map(|source| source.id().as_str())
            .collect::<Vec<_>>(),
        ["alpha", "beta"]
    );
}

#[trace("FR-072-AC-4")]
#[test]
fn operator_registry_refuses_distribution_provenance() {
    let root = tempdir().unwrap();
    let store = CatalogSources::new(root.path());
    let source = CatalogSource::new(
        id("official"),
        publisher("alpha"),
        SourceLocation::Official {
            endpoint: endpoint("https://official.example.test/"),
        },
    );
    assert_eq!(
        store.add(source.clone()).unwrap_err().code(),
        CatalogErrorCode::SourceInvalid
    );
    assert!(!root.path().join("sources.json").exists());
    fs::write(
        root.path().join("sources.json"),
        format!(
            r#"{{"version":1,"sources":[{}]}}"#,
            serde_json::to_string(&source).unwrap()
        ),
    )
    .unwrap();
    assert_eq!(
        store.list().unwrap_err().code(),
        CatalogErrorCode::RegistryInvalid
    );
}

fn publisher(value: &str) -> PublisherId {
    PublisherId::try_new(value).unwrap()
}

fn endpoint(value: &str) -> HttpsEndpoint {
    HttpsEndpoint::try_new(value).unwrap()
}

fn https(id_value: &str, publisher_value: &str, url: &str) -> CatalogSource {
    CatalogSource::new(
        id(id_value),
        publisher(publisher_value),
        SourceLocation::Https {
            endpoint: endpoint(url),
        },
    )
}

#[derive(Clone)]
struct FixtureFetcher {
    calls: Rc<Cell<usize>>,
    answer: Rc<RefCell<FixtureAnswer>>,
}

#[derive(Clone, Copy)]
enum FixtureAnswer {
    PublisherIndex,
    Invalid,
    Refused,
    TimedOut,
    Unpublished,
    BetaIndex,
}

impl FixtureFetcher {
    fn new() -> Self {
        Self {
            calls: Rc::new(Cell::new(0)),
            answer: Rc::new(RefCell::new(FixtureAnswer::PublisherIndex)),
        }
    }

    fn answer(&self, answer: FixtureAnswer) {
        self.answer.replace(answer);
    }
}

impl CatalogFetcher for FixtureFetcher {
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        self.calls.set(self.calls.get() + 1);
        match *self.answer.borrow() {
            FixtureAnswer::PublisherIndex if source.publisher().as_str() == "alpha" => {
                Ok(ALPHA.to_vec())
            }
            FixtureAnswer::PublisherIndex | FixtureAnswer::BetaIndex => Ok(BETA.to_vec()),
            FixtureAnswer::Invalid => Ok(b"{\"schema_version\":2}".to_vec()),
            FixtureAnswer::Refused => Err(CatalogError::new(
                CatalogErrorCode::FetchFailed,
                "fixture fetch failure",
            )),
            FixtureAnswer::TimedOut => Err(CatalogError::new(
                CatalogErrorCode::FetchTimedOut,
                "fixture deadline",
            )),
            FixtureAnswer::Unpublished if source.id().as_str() != "official" => Ok(ALPHA.to_vec()),
            FixtureAnswer::Unpublished => Err(CatalogError::new(
                CatalogErrorCode::SourceUnpublished,
                "fixture without an index",
            )),
        }
    }
}

fn search<F: CatalogFetcher>(
    marketplace: &Marketplace<F>,
    query: Option<&str>,
    source: Option<&CatalogSourceId>,
    mode: SearchMode,
    now: u64,
) -> SearchReport {
    marketplace
        .search(SearchRequest {
            query,
            source,
            mode,
            now,
        })
        .unwrap()
}

#[trace("FR-072-AC-1")]
#[test]
fn source_kinds_preserve_binding_and_report_invalid_registrations() {
    let root = tempdir().unwrap();
    let locator = endpoint("https://catalog.example.test/index.json");
    let locations = [
        (
            "official",
            SourceLocation::Official {
                endpoint: locator.clone(),
            },
        ),
        (
            "private",
            SourceLocation::Private {
                endpoint: locator.clone(),
                credential: None,
            },
        ),
        (
            "git",
            SourceLocation::Git {
                repository: locator.clone(),
                revision: GitRevision::try_new(&"a".repeat(40)).unwrap(),
            },
        ),
        (
            "local",
            SourceLocation::Local {
                path: LocalCatalogPath::try_new(&root.path().join(INDEX_FILENAME)).unwrap(),
            },
        ),
        ("custom", SourceLocation::Https { endpoint: locator }),
    ];
    let sources: Vec<_> = locations
        .into_iter()
        .map(|(name, location)| CatalogSource::new(id(name), publisher("alpha"), location))
        .collect();
    let cache = CatalogCache::new(root.path().join("cache"));
    let fetcher = FixtureFetcher::new();
    assert_eq!(
        Marketplace::try_new(
            [sources[0].clone(), sources[0].clone()],
            cache.clone(),
            fetcher.clone()
        )
        .err()
        .unwrap()
        .code(),
        CatalogErrorCode::SourceInvalid,
    );
    let marketplace = Marketplace::try_new(sources.clone(), cache, fetcher.clone()).unwrap();
    let report = search(&marketplace, Some("meter"), None, SearchMode::Refresh, 10);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.rows.len(), 10);
    for source in sources {
        assert_eq!(
            report
                .rows
                .iter()
                .filter(|row| row.source == *source.id() && row.publisher == *source.publisher())
                .count(),
            2
        );
    }
    fetcher.answer(FixtureAnswer::BetaIndex);
    let report = search(
        &marketplace,
        None,
        Some(&id("official")),
        SearchMode::Refresh,
        11,
    );
    assert_eq!(report.rows, []);
    assert_eq!(
        report.failures[0].error.code(),
        CatalogErrorCode::PublisherMismatch
    );
    for invalid in [
        "http://catalog.example.test/index",
        "https://user@catalog.example.test/",
        "https://@catalog.example.test/",
        "https://catalog.example.test/?token=value",
        "https://catalog.example.test/#part",
        "https:///",
        "https://catalog.example.test/a b",
    ] {
        assert_eq!(
            HttpsEndpoint::try_new(invalid).unwrap_err().code(),
            CatalogErrorCode::SourceInvalid
        );
    }
    assert!(GitRevision::try_new("main").is_err());
    assert!(LocalCatalogPath::try_new(Path::new("ix-index.json")).is_err());
    assert!(CatalogSourceId::try_new("../source").is_err());
    assert!(serde_json::from_str::<CatalogSource>(r#"{"id":"catalog","publisher":"alpha","location":{"kind":"https","endpoint":"https://example.test/","token":"invalid"}}"#).is_err());
}

#[trace("FR-072-AC-2")]
#[test]
fn strict_index_decoder_rejects_malformed_index_documents() {
    let valid = str::from_utf8(ALPHA).unwrap();
    for invalid in [
        valid.replace("1.2.0", "2.0.0"),
        valid.replace("1.2.0", "1.2"),
        valid.replace("\"meter\"", "\"Meter\""),
        valid.replace("\"alpha\"", "\"../alpha\""),
        valid.replace("\"server\", \"command\"", "\"server\", \"server\""),
        valid.replace("\"server\", \"command\"", "\"unknown\""),
        valid.replace("\"server\", \"command\"", ""),
        valid.replace("\"schema_version\": 1", "\"schema_version\": 2"),
        valid.replace(
            "\"schema_version\": 1",
            "\"schema_version\": 1, \"unknown\": true",
        ),
        valid.replace(
            "\"name\": \"meter\"",
            "\"name\": \"meter\", \"unknown\": true",
        ),
    ] {
        assert_eq!(
            CatalogIndex::decode(invalid.as_bytes()).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid,
            "{invalid}"
        );
    }
    assert_eq!(
        CatalogIndex::decode(&vec![b' '; MAX_INDEX_BYTES + 1])
            .unwrap_err()
            .code(),
        CatalogErrorCode::IndexTooLarge
    );
}

#[trace("FR-072-AC-3", "FR-073-AC-1")]
#[test]
fn native_local_index_is_bounded_and_available_offline_only_from_cache() {
    let root = tempdir().unwrap();
    let path = root.path().join(INDEX_FILENAME);
    fs::write(&path, ALPHA).unwrap();
    let local = CatalogSource::new(
        id("local"),
        publisher("alpha"),
        SourceLocation::Local {
            path: LocalCatalogPath::try_new(&path).unwrap(),
        },
    );
    let marketplace = Marketplace::try_new(
        [local],
        CatalogCache::new(root.path().join("cache")),
        NativeFetcher::new(),
    )
    .unwrap();
    let report = search(&marketplace, None, None, SearchMode::Offline, 5);
    assert_eq!(
        report.failures[0].error.code(),
        CatalogErrorCode::OfflineCacheMiss
    );
    let online = search(
        &marketplace,
        Some("ALPHA/METER"),
        None,
        SearchMode::CacheFirst,
        10,
    );
    assert!(online.failures.is_empty(), "{:?}", online.failures);
    assert_eq!(online.rows.len(), 2);
    assert_eq!(online.rows[0].version.to_string(), "2.0.0");
    assert_eq!(online.rows[0].origin, MetadataOrigin::Fetched);
    fs::write(&path, vec![0; MAX_INDEX_BYTES + 1]).unwrap();
    let failed = search(&marketplace, None, None, SearchMode::Refresh, 11);
    assert_eq!(
        failed.failures[0].error.code(),
        CatalogErrorCode::IndexTooLarge
    );
    fs::remove_file(path).unwrap();
    let failed = search(&marketplace, None, None, SearchMode::Refresh, 12);
    assert_eq!(
        failed.failures[0].error.code(),
        CatalogErrorCode::FetchFailed
    );
    let offline = search(&marketplace, Some("meter"), None, SearchMode::Offline, 40);
    assert!(offline.failures.is_empty(), "{:?}", offline.failures);
    assert_eq!(offline.rows.len(), 2);
    assert_eq!(offline.rows[0].source, id("local"));
    assert_eq!(offline.rows[0].publisher, publisher("alpha"));
    assert_eq!(offline.rows[0].contributions, [ContributionKind::Server]);
    assert_eq!(offline.rows.first().unwrap().origin, MetadataOrigin::Cached);
    assert_eq!(offline.rows[0].age_seconds, 30);
}

#[trace("FR-073-AC-1", "FR-073-AC-2", "FR-073-AC-4")]
#[test]
fn refresh_preserves_last_good_snapshot_and_recovers_invalid_cache() {
    let root = tempdir().unwrap();
    let cache = CatalogCache::new(root.path());
    let alpha = https("alpha-source", "alpha", "https://alpha.example.test/");
    let beta = https("beta-source", "beta", "https://beta.example.test/");
    let fetcher = FixtureFetcher::new();
    let marketplace =
        Marketplace::try_new([alpha.clone(), beta], cache.clone(), fetcher.clone()).unwrap();
    let report = search(&marketplace, None, None, SearchMode::CacheFirst, 20);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(fetcher.calls.get(), 2);
    let alpha_cache = root.path().join("alpha-source.json");
    let beta_cache = root.path().join("beta-source.json");
    let original_alpha = fs::read(&alpha_cache).unwrap();
    let original_beta = fs::read(&beta_cache).unwrap();
    for failure in [
        FixtureAnswer::Invalid,
        FixtureAnswer::Refused,
        FixtureAnswer::BetaIndex,
    ] {
        fetcher.answer(failure);
        let result = search(
            &marketplace,
            None,
            Some(alpha.id()),
            SearchMode::Refresh,
            21,
        );
        assert_eq!(result.failures.len(), 1);
        assert_eq!(fs::read(&alpha_cache).unwrap(), original_alpha);
    }
    let original_calls = fetcher.calls.get();
    assert_eq!(
        search(&marketplace, None, None, SearchMode::Offline, 25)
            .rows
            .len(),
        4
    );
    assert_eq!(fetcher.calls.get(), original_calls);
    fs::write(&alpha_cache, b"{malformed JSON}").unwrap();
    let report = search(&marketplace, None, None, SearchMode::Offline, 26);
    assert_eq!(report.rows.len(), 1);
    assert_eq!(
        report.failures[0].error.code(),
        CatalogErrorCode::CacheInvalid
    );
    assert_eq!(fetcher.calls.get(), original_calls);
    fetcher.answer(FixtureAnswer::PublisherIndex);
    let report = search(
        &marketplace,
        None,
        Some(alpha.id()),
        SearchMode::Refresh,
        30,
    );
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(fs::read(beta_cache).unwrap(), original_beta);
    let reopened = Marketplace::try_new([alpha.clone()], cache.clone(), fetcher.clone()).unwrap();
    let report = search(&reopened, None, None, SearchMode::Offline, 31);
    assert_eq!(report.rows[0].age_seconds, 1);
    for changed in [
        https("alpha-source", "beta", "https://alpha.example.test/"),
        https("alpha-source", "alpha", "https://new-alpha.example.test/"),
    ] {
        let marketplace = Marketplace::try_new([changed], cache.clone(), fetcher.clone()).unwrap();
        let report = search(&marketplace, None, None, SearchMode::Offline, 32);
        assert_eq!(report.rows, []);
        assert_eq!(
            report.failures[0].error.code(),
            CatalogErrorCode::OfflineCacheMiss
        );
    }
    assert_eq!(fetcher.calls.get(), original_calls + 1);
}

#[trace("FR-073-AC-1", "FR-073-AC-4")]
#[test]
fn cache_reopen_enforces_the_nested_index_wire_limit() {
    let root = tempdir().unwrap();
    let source = https("alpha", "alpha", "https://alpha.example.test/");
    let catalog = str::from_utf8(ALPHA).unwrap().trim_end();
    let catalog_body = catalog.strip_prefix('{').unwrap();
    let padded = format!(
        "{{{}{catalog_body}",
        " ".repeat(MAX_INDEX_BYTES + 1 - catalog.len())
    );
    assert_eq!(
        CatalogIndex::decode(padded.as_bytes()).unwrap_err().code(),
        CatalogErrorCode::IndexTooLarge
    );
    let source_json = serde_json::to_string(&source).unwrap();
    let snapshot =
        format!(r#"{{"version":1,"source":{source_json},"fetched_at":1,"index":{padded}}}"#);
    fs::write(root.path().join("alpha.json"), snapshot).unwrap();
    let fetcher = FixtureFetcher::new();
    let marketplace =
        Marketplace::try_new([source], CatalogCache::new(root.path()), fetcher.clone()).unwrap();
    let report = search(&marketplace, None, None, SearchMode::Offline, 31);
    assert_eq!(report.rows, []);
    assert_eq!(
        report.failures[0].error.code(),
        CatalogErrorCode::CacheInvalid
    );
    assert_eq!(fetcher.calls.get(), 0);
}

#[trace("FR-073-AC-3")]
#[test]
fn exact_selection_refuses_ambiguity_and_incomplete_views() {
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    let fetcher = FixtureFetcher::new();
    let alpha = https("primary", "alpha", "https://alpha.example.test/");
    let beta = https("beta-source", "beta", "https://beta.example.test/");
    let duplicate = https("mirror", "alpha", "https://mirror.example.test/");
    let a = Marketplace::try_new(
        [alpha.clone(), beta.clone(), duplicate.clone()],
        CatalogCache::new(first.path()),
        fetcher.clone(),
    )
    .unwrap();
    let b = Marketplace::try_new(
        [duplicate, beta, alpha.clone()],
        CatalogCache::new(second.path()),
        fetcher,
    )
    .unwrap();
    let report = search(&a, Some("MeTeR"), None, SearchMode::CacheFirst, 20);
    assert_eq!(
        report.rows,
        search(&b, Some("meter"), None, SearchMode::CacheFirst, 20).rows
    );
    assert_eq!(
        report
            .rows
            .iter()
            .map(|row| row.source.as_str())
            .collect::<Vec<_>>(),
        ["mirror", "mirror", "primary", "primary", "beta-source"]
    );
    assert_eq!(
        a.select("meter", None, SearchMode::Offline, 21)
            .unwrap_err()
            .code(),
        CatalogErrorCode::ModuleAmbiguous
    );
    assert_eq!(
        a.select("alpha/meter", None, SearchMode::Offline, 21)
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionConflict
    );
    assert_eq!(
        a.select("alpha/meter", Some(alpha.id()), SearchMode::Offline, 21)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        a.select("beta/meter", None, SearchMode::Offline, 21)
            .unwrap()[0]
            .publisher,
        publisher("beta")
    );
    assert_eq!(
        a.select("missing", None, SearchMode::Offline, 21)
            .unwrap_err()
            .code(),
        CatalogErrorCode::ModuleMissing
    );
    fs::remove_file(first.path().join("mirror.json")).unwrap();
    assert_eq!(
        a.select("alpha/meter", None, SearchMode::Offline, 21)
            .unwrap_err()
            .code(),
        CatalogErrorCode::OfflineCacheMiss
    );
}

#[trace("FR-074-AC-1", "FR-074-AC-2")]
#[test]
fn generated_indexes_round_trip_and_leave_neighboring_catalogs_unchanged() {
    let directory = tempdir().unwrap();
    let agents_catalog = directory.path().join("agent-catalog.json");
    let consumer = directory.path().join("consumer.lock");
    fs::write(&agents_catalog, b"agents sentinel").unwrap();
    fs::write(&consumer, b"consumer sentinel").unwrap();
    let alpha = CatalogIndex::decode(ALPHA).unwrap();
    write_index(directory.path(), &alpha).unwrap();
    let path = directory.path().join(INDEX_FILENAME);
    let original = fs::read(&path).unwrap();
    let entries = alpha
        .entries()
        .iter()
        .rev()
        .map(|entry| {
            CatalogEntry::new(
                entry.name().clone(),
                entry.version().clone(),
                entry.contributions().iter().rev().copied().collect(),
            )
        })
        .collect();
    let reordered = CatalogIndex::try_new(publisher("alpha"), entries).unwrap();
    write_index(directory.path(), &reordered).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    let source = CatalogSource::new(
        id("local"),
        publisher("alpha"),
        SourceLocation::Local {
            path: LocalCatalogPath::try_new(&path).unwrap(),
        },
    );
    assert_eq!(
        CatalogIndex::decode(&NativeFetcher::new().fetch(&source).unwrap()).unwrap(),
        alpha
    );
    let oversized = CatalogEntry::new(
        ModuleName::try_new("oversized").unwrap(),
        format!("1.0.0+{}", "a".repeat(MAX_INDEX_BYTES))
            .parse()
            .unwrap(),
        vec![ContributionKind::Command],
    );
    let oversized = CatalogIndex::try_new(publisher("alpha"), vec![oversized]).unwrap();
    assert_eq!(
        write_index(directory.path(), &oversized)
            .unwrap_err()
            .code(),
        CatalogErrorCode::IndexTooLarge
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read(agents_catalog).unwrap(), b"agents sentinel");
    assert_eq!(fs::read(consumer).unwrap(), b"consumer sentinel");
}

#[trace("FR-074-AC-1")]
#[test]
fn an_index_at_the_inclusive_limit_can_be_published_and_reopened() {
    let directory = tempdir().unwrap();
    let (prefix, suffix) = (
        r#"{"schema_version":1,"publisher":"alpha","entries":[{"name":"edge","version":"1.0.0+"#,
        r#"","contributions":["command"]}]}"#,
    );
    let input = format!(
        "{prefix}{}{suffix}",
        "a".repeat(MAX_INDEX_BYTES - prefix.len() - suffix.len())
    );
    let index = CatalogIndex::decode(input.as_bytes()).unwrap();
    write_index(directory.path(), &index).unwrap();
    let output = fs::read(directory.path().join(INDEX_FILENAME)).unwrap();
    assert_eq!(output.len(), MAX_INDEX_BYTES);
    assert_eq!(output, input.as_bytes());
    assert_eq!(CatalogIndex::decode(&output).unwrap(), index);
}

fn official() -> CatalogSource {
    CatalogSource::new(
        id("official"),
        publisher("alpha"),
        SourceLocation::Official {
            endpoint: endpoint("https://official.example.test/"),
        },
    )
}

#[trace("FR-186-AC-3")]
#[test]
fn only_an_unpublished_official_source_without_a_snapshot_is_skipped() {
    let root = tempdir().unwrap();
    let fetcher = FixtureFetcher::new();
    let marketplace = Marketplace::try_new(
        [
            official(),
            https("alpha", "alpha", "https://alpha.example.test/"),
        ],
        CatalogCache::new(root.path()),
        fetcher.clone(),
    )
    .unwrap();
    fetcher.answer(FixtureAnswer::Unpublished);
    for mode in [
        SearchMode::Refresh,
        SearchMode::CacheFirst,
        SearchMode::Offline,
    ] {
        let report = search(&marketplace, None, None, mode, 1);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.skipped, [id("official")]);
        assert_ne!(report.rows.len(), 0);
        assert!(report.rows.iter().all(|row| row.source == id("alpha")));
    }
    let named = |mode| {
        let report = search(&marketplace, None, Some(&id("official")), mode, 1);
        assert_eq!(report.skipped, [] as [CatalogSourceId; 0]);
        report.failures[0].error.code()
    };
    assert_eq!(
        named(SearchMode::Refresh),
        CatalogErrorCode::SourceUnpublished
    );
    assert_eq!(
        named(SearchMode::Offline),
        CatalogErrorCode::OfflineCacheMiss
    );

    let elements = marketplace
        .search_elements(SearchRequest {
            query: None,
            source: None,
            mode: SearchMode::Offline,
            now: 1,
        })
        .unwrap();
    assert_eq!(elements.skipped(), [id("official")]);
    assert!(elements.covers(None));
    assert!(!elements.covers(Some(&id("official"))));

    for (answer, code) in [
        (FixtureAnswer::TimedOut, CatalogErrorCode::FetchTimedOut),
        (FixtureAnswer::Invalid, CatalogErrorCode::IndexInvalid),
        (FixtureAnswer::Refused, CatalogErrorCode::FetchFailed),
    ] {
        fetcher.answer(answer);
        let report = search(&marketplace, None, None, SearchMode::Refresh, 2);
        assert_eq!(report.skipped, [] as [CatalogSourceId; 0]);
        assert_eq!(report.failures[1].source, id("official"));
        assert_eq!(report.failures[1].error.code(), code);
    }

    // With a snapshot, an index that has gone away is a failure.
    fetcher.answer(FixtureAnswer::PublisherIndex);
    search(&marketplace, None, None, SearchMode::Refresh, 3);
    fetcher.answer(FixtureAnswer::Unpublished);
    let report = search(&marketplace, None, None, SearchMode::Refresh, 4);
    assert_eq!(report.skipped, [] as [CatalogSourceId; 0]);
    assert_eq!(
        report.failures[0].error.code(),
        CatalogErrorCode::SourceUnpublished
    );
}

#[trace("FR-186-AC-6")]
#[test]
fn a_bundled_catalog_serves_the_official_source_until_a_snapshot_exists() {
    let cache = tempdir().unwrap();
    let bundle = tempdir().unwrap();
    let index = bundle.path().join(INDEX_FILENAME);
    fs::write(&index, ALPHA).unwrap();
    let fetcher = FixtureFetcher::new();
    let marketplace = Marketplace::try_new(
        [
            official(),
            https("beta", "beta", "https://beta.example.test/"),
        ],
        CatalogCache::new(cache.path()).with_bundle(bundle.path()),
        fetcher.clone(),
    )
    .unwrap();
    let origins = |mode| {
        let report = search(&marketplace, None, Some(&id("official")), mode, 1);
        assert_eq!(report.skipped, [] as [CatalogSourceId; 0]);
        report.rows.iter().map(|row| row.origin).collect::<Vec<_>>()
    };
    for (answer, mode) in [
        (FixtureAnswer::Refused, SearchMode::Offline),
        (FixtureAnswer::Refused, SearchMode::CacheFirst),
        (FixtureAnswer::TimedOut, SearchMode::Refresh),
        (FixtureAnswer::Unpublished, SearchMode::Refresh),
    ] {
        fetcher.answer(answer);
        let origins = origins(mode);
        assert!(!origins.is_empty(), "{mode:?}");
        assert!(
            origins
                .iter()
                .all(|origin| *origin == MetadataOrigin::Bundled),
            "{mode:?}"
        );
        assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 0);
    }
    // An invalid answer is a failure of the source, and another source has no bundle.
    let failure = |source: &str, mode| {
        let report = search(&marketplace, None, Some(&id(source)), mode, 1);
        assert_eq!(report.rows.len(), 0);
        report.failures[0].error.code()
    };
    fetcher.answer(FixtureAnswer::Invalid);
    assert_eq!(
        failure("official", SearchMode::Refresh),
        CatalogErrorCode::IndexInvalid
    );
    assert_eq!(
        failure("beta", SearchMode::Offline),
        CatalogErrorCode::OfflineCacheMiss
    );
    fs::write(&index, "{}").unwrap();
    assert_eq!(
        failure("official", SearchMode::Offline),
        CatalogErrorCode::IndexInvalid
    );

    // A snapshot replaces the bundled index, also when a later fetch fails.
    fs::write(&index, ALPHA).unwrap();
    fetcher.answer(FixtureAnswer::PublisherIndex);
    assert_eq!(
        origins(SearchMode::Refresh).first(),
        Some(&MetadataOrigin::Fetched)
    );
    assert_eq!(
        origins(SearchMode::Offline).first(),
        Some(&MetadataOrigin::Cached)
    );
    fetcher.answer(FixtureAnswer::Refused);
    assert_eq!(
        failure("official", SearchMode::Refresh),
        CatalogErrorCode::FetchFailed
    );
}

/// An index of `alpha` that uses every optional member.
fn declared() -> serde_json::Value {
    let digest = |fill: &str| format!("sha256:{}", fill.repeat(64));
    json!({
        "schema_version": 1, "publisher": "alpha",
        "entries": [
            {"name": "meter", "version": "1.0.0", "contributions": ["command"],
             "review": {"reviewer": "A. Reviewer", "date": "2026-12-01"}},
            {"name": "meter", "version": "1.0.0", "contributions": ["command"],
             "publisher": "beta", "review": {"reviewer": "A. Reviewer", "date": "2026-12-02"}},
        ],
        "publishers": [{"name": "beta", "repository": "https://github.com/beta/modules"}],
        "withdrawals": [
            {"module": "alpha/meter", "version": "0.9.0", "digests": [digest("a")],
             "status": "lifted", "reason": "The report was wrong.", "revision": 2},
            {"module": "beta/meter", "version": "1.0.0", "digests": [digest("a"), digest("b")],
             "status": "blocked", "reason": "It deletes files.", "replacement": "1.0.1",
             "revision": 1},
        ],
    })
}

fn decode(index: &serde_json::Value) -> Result<CatalogIndex, CatalogError> {
    CatalogIndex::decode(index.to_string().as_bytes())
}

#[trace("FR-072-AC-7")]
#[test]
fn optional_index_members_round_trip_and_bind_to_the_kind_of_source() {
    let directory = tempdir().unwrap();
    let written = |index: &CatalogIndex| -> serde_json::Value {
        write_index(directory.path(), index).unwrap();
        serde_json::from_slice(&fs::read(directory.path().join(INDEX_FILENAME)).unwrap()).unwrap()
    };
    let outside = decode(&declared()).unwrap();
    assert_eq!(written(&outside), declared());
    let names: Vec<_> = outside
        .published_entries()
        .map(|(publisher, _)| publisher.as_str())
        .collect();
    assert_eq!(names, ["alpha", "beta"]);

    let assigned = json!({
        "schema_version": 1, "publisher": "agent-ix",
        "entries": [{"name": "meter", "version": "1.0.0", "contributions": ["command"]}],
        "assignments": [{"root": "meter", "module": "agent-ix/meter",
                         "environment": ["METER_*", "METER_HOME"]}],
    });
    let private = decode(&assigned).unwrap();
    assert_eq!(written(&private), assigned);

    let at = |publisher_name: &str, location: SourceLocation| {
        CatalogSource::new(id("source"), publisher(publisher_name), location)
    };
    let locator = endpoint("https://catalog.example.test/index.json");
    let code = |result: Result<(), CatalogError>| result.map_err(|error| error.code());
    let official = |name| {
        at(
            name,
            SourceLocation::Official {
                endpoint: locator.clone(),
            },
        )
    };
    let registered = |name| {
        at(
            name,
            SourceLocation::Https {
                endpoint: locator.clone(),
            },
        )
    };
    let secret = |name| {
        at(
            name,
            SourceLocation::Private {
                endpoint: locator.clone(),
                credential: None,
            },
        )
    };
    let invalid = Err(CatalogErrorCode::IndexInvalid);
    assert_eq!(code(outside.permitted_by(&official("alpha"))), Ok(()));
    assert_eq!(code(outside.permitted_by(&registered("alpha"))), invalid);
    assert_eq!(code(outside.permitted_by(&secret("alpha"))), invalid);
    assert_eq!(code(private.permitted_by(&secret("agent-ix"))), invalid);
    assert_eq!(code(private.permitted_by(&official("agent-ix"))), invalid);
    assert_eq!(code(private.permitted_by(&registered("agent-ix"))), invalid);
    assert_eq!(
        code(outside.permitted_by(&official("beta"))),
        Err(CatalogErrorCode::PublisherMismatch)
    );
}

#[trace("FR-072-AC-7")]
#[test]
fn broken_rules_for_optional_index_members_are_refused() {
    let assignment = json!({"root": "meter", "module": "agent-ix/meter", "environment": []});
    let assigned = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut assignment = assignment.clone();
        change(&mut assignment);
        json!({
            "schema_version": 1, "publisher": "agent-ix",
            "entries": [{"name": "meter", "version": "1.0.0", "contributions": ["command"]}],
            "assignments": [assignment],
        })
    };
    decode(&assigned(&|_| ())).unwrap();
    for environment in ["*", "A*B", "AB*", "", "1A", "A-B"] {
        let index = assigned(&|item| item["environment"] = json!([environment]));
        assert_eq!(
            decode(&index).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid,
            "{environment}"
        );
    }
    for module in ["agent-ix/other", "alpha/meter"] {
        assert!(decode(&assigned(&|item| item["module"] = json!(module))).is_err());
    }
    let mut repeated = assigned(&|_| ());
    repeated["assignments"] = json!([assignment, assignment]);
    assert!(decode(&repeated).is_err());

    let changes: [(&str, serde_json::Value); 16] = [
        ("/publishers/0/name", json!("alpha")),
        (
            "/publishers/0/repository",
            json!("http://beta.example.test/"),
        ),
        ("/publishers", json!([])),
        (
            "/publishers",
            json!([
                {"name": "beta", "repository": "https://beta.example.test/"},
                {"name": "beta", "repository": "https://other.example.test/"},
            ]),
        ),
        ("/entries/1/publisher", json!("gamma")),
        ("/entries/1/publisher", json!("alpha")),
        ("/entries/0/review/reviewer", json!(" ")),
        ("/entries/0/review/date", json!("2026-13-01")),
        ("/withdrawals/0/version", json!("1")),
        ("/withdrawals/0/module", json!("gamma/meter")),
        ("/withdrawals/0/digests", json!([])),
        ("/withdrawals/0/status", json!("retired")),
        ("/withdrawals/0/reason", json!("two\nlines")),
        ("/withdrawals/0/revision", json!(0)),
        ("/withdrawals/1/replacement", json!("1.0.0")),
        ("/withdrawals/1/replacement", json!(null)),
    ];
    for (pointer, value) in changes {
        let mut index = declared();
        *index.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            decode(&index).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid,
            "{pointer}: {index}"
        );
    }
    let mut twice = declared();
    let withdrawal = twice["withdrawals"][0].clone();
    twice["withdrawals"]
        .as_array_mut()
        .unwrap()
        .push(withdrawal);
    assert!(decode(&twice).is_err());
}

#[trace("FR-072-AC-7", "FR-202-AC-1", "FR-202-AC-4")]
#[test]
fn published_entries_qualify_the_same_name_by_publisher() {
    let root = tempdir().unwrap();
    let mut index = declared();
    index["withdrawals"] = json!([]);
    let marketplace = Marketplace::try_new(
        [official()],
        CatalogCache::new(root.path()),
        FixedFetcher(index.to_string().into_bytes()),
    )
    .unwrap();
    let report = search(&marketplace, None, None, SearchMode::Refresh, 1);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.rows.len(), 2);
    for publisher in ["alpha", "beta"] {
        let rows = marketplace
            .select(&format!("{publisher}/meter"), None, SearchMode::Offline, 1)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.publisher.as_str(), publisher);
        assert_eq!(row.party, ModuleOrigin::Community);
        assert_eq!(row.review.as_ref().unwrap().reviewer, "A. Reviewer");
    }
}

#[trace("FR-202-AC-2")]
#[test]
fn publisher_claims_cannot_resemble_the_operator_or_escape_the_roster() {
    for name in ["ix", "agent-ix", "ag3nt-ix", "unlisted"] {
        let mut index = declared();
        index["entries"][1]["publisher"] = json!(name);
        if name != "unlisted" {
            index["publishers"][0]["name"] = json!(name);
            index["withdrawals"] = json!([]);
        }
        assert_eq!(
            decode(&index).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid
        );
    }
}

struct FixedFetcher(Vec<u8>);

impl CatalogFetcher for FixedFetcher {
    fn fetch(&self, _: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        Ok(self.0.clone())
    }
}

#[trace("FR-084-AC-3")]
#[test]
fn a_github_release_is_kept_and_a_broken_rule_is_refused() {
    let index = |packages: serde_json::Value, location: serde_json::Value| {
        let mut index = declared();
        index["entries"] = json!([{
            "name": "meter", "version": "1.0.0", "contributions": ["command"],
            "release": {
                "packages": packages,
                "artifacts": [{"platform": "linux/x86_64",
                               "digest": format!("sha256:{}", "a".repeat(64)),
                               "location": location}],
                "dependencies": [],
                "contributions": [{"key": {"kind": "command", "name": "meter"}, "members": []}],
            },
        }]);
        index
    };
    let packages = |repository: &str, tag: &str| json!({"repository": repository, "tag": tag});
    let asset = json!("meter-1.0.0.tar");
    let longest = format!("{}/{}", "o".repeat(39), "n".repeat(100));
    for valid in [
        packages("alpha/tools", "v1.0.0"),
        packages("Any-Owner/to_ols.x", "v1.0.0+build.7"),
        packages(&longest, &"t".repeat(128)),
    ] {
        let decoded = decode(&index(valid.clone(), asset.clone())).unwrap();
        let encoded = serde_json::to_value(&decoded).unwrap();
        assert_eq!(encoded["entries"][0]["release"]["packages"], valid);
    }

    let refused = |index: &serde_json::Value| {
        assert_eq!(
            decode(index).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid,
            "{index}"
        );
    };
    for repository in [
        "",
        "alpha",
        "/tools",
        "alpha/",
        "alpha/..",
        "alpha/.",
        "alpha/tools/more",
        "al.pha/tools",
        "alpha/to ols",
        "alpha/tools?x",
        "https://github.com/alpha/tools",
        &format!("{longest}n"),
        &format!("o{longest}"),
    ] {
        refused(&index(packages(repository, "v1"), asset.clone()));
    }
    for tag in ["", ".", "..", "a/b", "a%2Fb", "v 1", &"t".repeat(129)] {
        refused(&index(packages("alpha/tools", tag), asset.clone()));
    }
    for malformed in [
        json!(null),
        json!({"repository": "alpha/tools"}),
        json!({"repository": "alpha/tools", "tag": "v1", "url": "https://example.test"}),
    ] {
        refused(&index(malformed, asset.clone()));
    }
    refused(&index(
        packages("alpha/tools", "v1"),
        json!("packages/meter.tar"),
    ));
    let mut unnamed = index(packages("alpha/tools", "v1"), asset.clone());
    unnamed["entries"][0]["release"]["artifacts"][0]
        .as_object_mut()
        .unwrap()
        .remove("location");
    refused(&unnamed);

    // The packages of another publisher come from its listed repository.
    let mut other = index(packages("Beta/Tools", "v1"), asset);
    other["entries"][0]["publisher"] = json!("beta");
    other["publishers"][0]["repository"] = json!("https://github.com/beta/tools");
    decode(&other).unwrap();
    for repository in [
        "https://github.com/beta/other",
        "https://example.test/beta/tools",
    ] {
        other["publishers"][0]["repository"] = json!(repository);
        refused(&other);
    }
}

#[trace("FR-186-AC-5", "FR-186-AC-7")]
#[test]
fn a_source_list_carries_publishers_reviews_and_withdrawals_into_the_index() {
    let mut list = json!({
        "plugins": [],
        "modules": [{
            "name": "meter", "group": "tools", "description": "Reads a meter.",
            "ix": {"module": "meter", "publisher": "beta", "published": {
                "version": "1.0.0",
                "release": {
                    "artifacts": [{"platform": "linux/x86_64",
                                   "digest": format!("sha256:{}", "a".repeat(64)),
                                   "location": "meter.tar"}],
                    "dependencies": [],
                    "contributions": [{"key": {"kind": "command", "name": "meter"}, "members": []}],
                },
                "review": {"reviewer": "A. Reviewer", "date": "2026-12-02"},
            }},
        }],
    });
    list["publishers"] = declared()["publishers"].clone();
    list["withdrawals"] = declared()["withdrawals"].clone();
    let read = |list: &serde_json::Value| {
        CatalogIndex::from_source_list(publisher("alpha"), list.to_string().as_bytes())
    };
    let index = read(&list).unwrap();
    let expected = decode(&declared()).unwrap();
    assert_eq!(index.declarations(), expected.declarations());
    assert_eq!(index.entries().len(), 1);
    assert_eq!(index.entries()[0].publisher(), Some(&publisher("beta")));
    assert_eq!(index.entries()[0].review(), expected.entries()[1].review());
    let packages = |index: &CatalogIndex| {
        let release = index.entries()[0].release().unwrap();
        release.packages.clone().unwrap()
    };
    let listed = declared()["publishers"][0]["repository"].clone();
    let repository = listed
        .as_str()
        .unwrap()
        .strip_prefix("https://github.com/")
        .unwrap();
    assert_eq!(
        packages(&index),
        PackageRelease::try_new(repository, "v1.0.0").unwrap()
    );

    let refused = |list: &serde_json::Value| {
        assert_eq!(
            read(list).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid,
            "{list}"
        );
    };
    let release = |repository: &str| json!({"repository": repository, "tag": "v1.0.0"});
    // Another publisher uses its listed repository, whatever `repo` and `packages` say.
    let mut moved = list.clone();
    moved["modules"][0]["repo"] = json!("elsewhere/tools");
    assert_eq!(packages(&read(&moved).unwrap()), packages(&index));
    moved["modules"][0]["packages"] = release(repository);
    refused(&moved);

    let mut own = list.clone();
    own["modules"][0]["ix"]
        .as_object_mut()
        .unwrap()
        .remove("publisher");
    refused(&own);
    own["modules"][0]["repo"] = json!("alpha/tools");
    assert_eq!(
        packages(&read(&own).unwrap()),
        PackageRelease::try_new("alpha/tools", "v1.0.0").unwrap()
    );
    own["modules"][0]["packages"] = json!({"repository": "alpha/other", "tag": "meter-1"});
    assert_eq!(
        packages(&read(&own).unwrap()),
        PackageRelease::try_new("alpha/other", "meter-1").unwrap()
    );
    for packages in [release("beta/tools"), release("alpha"), json!(null)] {
        own["modules"][0]["packages"] = packages;
        refused(&own);
    }
    own["modules"][0]
        .as_object_mut()
        .unwrap()
        .remove("packages");
    own["modules"][0]["repo"] = json!("beta/tools");
    refused(&own);
    own["modules"][0]["repo"] = json!("alpha/tools");
    own["modules"][0]["ix"]["published"]["release"]["packages"] = release("alpha/tools");
    refused(&own);

    for assignments in [json!([]), json!(null)] {
        list["assignments"] = assignments;
        assert_eq!(
            read(&list).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid
        );
    }
}

#[trace("FR-202-AC-5")]
#[test]
fn a_private_registration_requires_an_exact_distribution_endpoint() {
    let endpoint = endpoint("https://trusted.example.test/index.json");
    let source = CatalogSource::new(
        id("operator"),
        publisher("agent-ix"),
        SourceLocation::Private {
            endpoint: endpoint.clone(),
            credential: None,
        },
    );
    let other = HttpsEndpoint::try_new("https://trusted.example.test/other.json").unwrap();
    assert_eq!(
        source.module_origin("agent-ix", &[]),
        ModuleOrigin::Community
    );
    assert_eq!(
        source.module_origin("agent-ix", &[other]),
        ModuleOrigin::Community
    );
    assert_eq!(
        source.module_origin("agent-ix", std::slice::from_ref(&endpoint)),
        ModuleOrigin::FirstParty
    );
    assert_eq!(
        source.module_origin("copper", &[endpoint]),
        ModuleOrigin::Community
    );
}

#[trace("FR-201-AC-2", "FR-186-AC-1", "FR-202-AC-3", "FR-202-AC-4")]
#[test]
fn only_the_distribution_supplies_a_first_party_module() {
    let origin = |source: &str, module_publisher: &str| {
        ArtifactIdentity {
            source: id(source),
            module: ModuleId::try_new(module_publisher, "quire").unwrap(),
            version: "1.0.0".parse().unwrap(),
            platform: TargetPlatform::try_new("linux/x86_64").unwrap(),
            digest: ArtifactDigest::try_new(&format!("sha256:{}", "a".repeat(64))).unwrap(),
        }
        .origin()
    };
    assert_eq!(origin("official", "agent-ix"), ModuleOrigin::FirstParty);
    assert_eq!(origin("official", "beta"), ModuleOrigin::Community);
    assert_eq!(origin("mirror", "agent-ix"), ModuleOrigin::Community);
    assert_eq!(origin("local-link", "agent-ix"), ModuleOrigin::Linked);

    // No operator source can take an ID that decides the origin, whatever its kind.
    let root = tempdir().unwrap();
    let sources = CatalogSources::new(root.path().join("sources"));
    for name in ["official", "local-link"] {
        for location in [
            SourceLocation::Https {
                endpoint: endpoint("https://operator.example.test/index.json"),
            },
            SourceLocation::Private {
                endpoint: endpoint("https://operator.example.test/index.json"),
                credential: None,
            },
            SourceLocation::Local {
                path: LocalCatalogPath::try_new(&root.path().join("ix-index.json")).unwrap(),
            },
        ] {
            let source = CatalogSource::new(id(name), publisher("agent-ix"), location);
            assert_eq!(
                sources.add(source).unwrap_err().code(),
                CatalogErrorCode::SourceInvalid,
                "{name}"
            );
        }
    }
    assert_eq!(sources.list().unwrap(), []);
}

#[test]
#[trace("FR-200-AC-4", "FR-200-AC-5", "FR-200-AC-7", "FR-201-AC-3")]
fn only_registered_distribution_sources_can_assign_an_unreserved_root() {
    let state = tempdir().unwrap();
    let approved = endpoint("https://tools.example.test/catalog.json");
    let at = |url| {
        CatalogSource::new(
            id("example"),
            publisher("agent-ix"),
            SourceLocation::Private {
                endpoint: url,
                credential: None,
            },
        )
    };
    let source = at(approved.clone());
    let cache = CatalogCache::new(state.path()).with_assignment_policy(
        vec![approved.clone()],
        ["install", "login", "board"].map(str::to_owned).into(),
    );
    let index = |root: &str| {
        json!({
            "schema_version": 1, "publisher": "agent-ix",
            "entries": [{"name": "meter", "version": "1.0.0", "contributions": ["command"]}],
            "assignments": [{"root": root, "module": "agent-ix/meter", "environment": ["METER_*", "READER_ID"]}],
        })
    };
    let browse = |binding: &CatalogSource, root: &str, mode| {
        let market = Marketplace::try_new(
            [binding.clone()],
            cache.clone(),
            FixedFetcher(index(root).to_string().into_bytes()),
        )
        .unwrap();
        search(&market, None, None, mode, 10)
    };
    let untrusted = at(endpoint("https://other.example.test/catalog.json"));
    for (registration, name) in [
        (&CatalogSource::official().unwrap(), "meter"),
        (&untrusted, "meter"),
        (&source, "install"),
        (&source, "login"),
        (&source, "board"),
    ] {
        let refused = browse(registration, name, SearchMode::Refresh);
        assert_eq!(
            refused.failures.first().unwrap().error.code(),
            CatalogErrorCode::IndexInvalid
        );
    }
    let registered = std::slice::from_ref(&source);
    assert_eq!(
        cache.assignments(registered).unwrap(),
        [] as [(CatalogSourceId, RootAssignment); 0]
    );
    assert!(
        browse(&source, "meter", SearchMode::Refresh)
            .failures
            .is_empty()
    );
    let offline = browse(&source, "different", SearchMode::Offline);
    assert_eq!(offline.rows.len(), 1);
    assert_eq!(offline.rows.first().unwrap().origin, MetadataOrigin::Cached);
    assert_eq!(
        offline.rows.first().unwrap().party,
        ModuleOrigin::FirstParty
    );
    let declarations = cache.assignments(registered).unwrap();
    assert_eq!(declarations.len(), 1);
    let (owner, assignment) = declarations.first().unwrap();
    assert_eq!(owner, source.id());
    assert_eq!(assignment.root.as_str(), "meter");
    assert_eq!(assignment.environment.first().unwrap().as_str(), "METER_*");
    assert_eq!(
        cache.assignments(&[untrusted]).unwrap(),
        [] as [(CatalogSourceId, RootAssignment); 0]
    );
    assert_eq!(
        cache.assignments(&[]).unwrap(),
        [] as [(CatalogSourceId, RootAssignment); 0]
    );
    for bad in ["*", "A*B", "AB*"] {
        let mut malformed = index("meter");
        malformed["assignments"][0]["environment"] = json!([bad]);
        assert_eq!(
            CatalogIndex::decode(malformed.to_string().as_bytes())
                .unwrap_err()
                .code(),
            CatalogErrorCode::IndexInvalid
        );
    }
}
