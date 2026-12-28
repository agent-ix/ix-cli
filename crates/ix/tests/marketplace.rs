// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native marketplace discovery against synthetic publisher indexes.

#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

#[path = "support/package.rs"]
mod package;

use std::collections::BTreeSet;
use std::env::consts::{ARCH, OS};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

use ix_cli_kit::Outcome;
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, CatalogArtifacts,
    Installer, Uninterrupted,
};
use ix_marketplace::{
    CatalogCache, CatalogError, CatalogErrorCode, CatalogFetcher, CatalogIndex, CatalogSource,
    INDEX_FILENAME, InstallScope, Marketplace, ModuleName, ModuleRequest, NativeFetcher,
    OFFICIAL_INDEX_URL, PackageFetcher, PackageLocation, PackageRelease, ResolutionRequest,
    SearchMode, SearchRequest, SourceLocation, TargetPlatform,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const HOST: &str = env!("CARGO_BIN_EXE_ix");
const INDEX: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/alpha.json");

fn ix(root: &Path, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Output {
    ix_with(root, "off", args)
}

/// Run the host with one setting for the official catalog.
fn ix_with(
    root: &Path,
    official: &str,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Output {
    Command::new(HOST)
        .env("IX_OFFICIAL_CATALOG", official)
        .args(["--diagnostics-format=json", "--config-root"])
        .arg(root)
        .args(args)
        .output()
        .expect("run native ix")
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr.as_slice(), b"");
}

fn result(output: &Output) -> Value {
    success(output);
    serde_json::from_slice(&output.stdout).expect("JSON result")
}

fn failure(output: &Output, outcome: Outcome, code: &str) -> Value {
    assert_eq!(
        output.status.code(),
        Some(i32::from(outcome.code())),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), b"");
    let diagnostic: Value = serde_json::from_slice(&output.stderr).expect("JSON diagnostic");
    assert_eq!(diagnostic["kind"], code);
    diagnostic
}

fn add_local(root: &Path, index: &Path) {
    let args = [
        "marketplace",
        "add",
        "fixture",
        "--kind",
        "local",
        "--location",
    ];
    success(&ix(
        root,
        args.map(OsStr::new).into_iter().chain([
            index.as_os_str(),
            OsStr::new("--publisher"),
            OsStr::new("alpha"),
        ]),
    ));
}

fn add_private(root: &Path) {
    success(&ix(
        root,
        [
            "marketplace",
            "add",
            "private",
            "--kind",
            "private",
            "--location",
            "https://vendor.example.test/catalog.json",
            "--publisher",
            "alpha",
            "--credential-ref",
            "marketplace/authorization",
        ],
    ));
}

#[trace("FR-072-AC-4", "FR-072-AC-5")]
#[test]
fn marketplace_source_commands_preserve_user_root_and_credential_reference() {
    let selected = tempdir().expect("selected root");
    let separate = tempdir().expect("separate root");
    let root = selected.path();
    success(&ix(root, ["marketplace", "add", "Alpha/Shared.Catalog"]));
    add_private(root);
    let listed = result(&ix(root, ["marketplace", "list", "--json"]));
    assert_eq!(listed[0]["id"], "alpha-shared-catalog");
    assert_eq!(listed[0]["publisher"], "alpha");
    assert_eq!(
        listed[0]["location"]["endpoint"],
        "https://raw.githubusercontent.com/alpha/shared.catalog/HEAD/ix-index.json"
    );
    assert_eq!(
        listed[1]["location"]["credential"],
        "marketplace/authorization"
    );
    assert_eq!(
        result(&ix(separate.path(), ["marketplace", "list", "--json"])),
        serde_json::json!([])
    );
    let registry = root.join("marketplace/sources.json");
    let before = fs::read(&registry).expect("source registry");
    failure(
        &ix(root, ["marketplace", "add", "alpha/shared.catalog"]),
        Outcome::Invalid,
        "catalog_source_invalid",
    );
    failure(
        &ix(root, ["marketplace", "add", "alpha/../another"]),
        Outcome::Invalid,
        "catalog_source_invalid",
    );
    failure(
        &ix(
            root,
            [
                "marketplace",
                "add",
                "official",
                "--kind",
                "official",
                "--publisher",
                "alpha",
                "--location",
                "https://official.example.test/",
            ],
        ),
        Outcome::Invalid,
        "invalid_invocation",
    );
    assert_eq!(fs::read(registry).expect("unchanged registry"), before);
    let diagnostic = failure(
        &ix(root, ["marketplace", "refresh", "--source", "private"]),
        Outcome::Refused,
        "catalog_credential_unavailable",
    );
    assert_eq!(diagnostic["subject"], "private");
    success(&ix(root, ["marketplace", "remove", "alpha-shared-catalog"]));
    let listed = result(&ix(root, ["marketplace", "list", "--json"]));
    assert_eq!(listed.as_array().expect("source list").len(), 1);
    assert_eq!(listed[0]["id"], "private");
}

#[trace("FR-073-AC-5", "FR-074-AC-3")]
#[test]
fn marketplace_search_routes_use_generated_indexes_and_respect_offline_mode() {
    let directory = tempdir().expect("publisher directory");
    let config = tempdir().expect("user root");
    let root = config.path();
    let input = directory.path().join("input.json");
    let neighbor = directory.path().join("agent-catalog.json");
    let index = directory.path().join(INDEX_FILENAME);
    fs::write(&input, INDEX).expect("author index");
    fs::write(&neighbor, b"agent catalog fixture").expect("neighbor catalog");
    success(&ix(
        root,
        [
            OsStr::new("marketplace"),
            OsStr::new("index"),
            input.as_os_str(),
            OsStr::new("--output-dir"),
            directory.path().as_os_str(),
        ],
    ));
    assert_eq!(
        fs::read(neighbor).expect("neighbor catalog"),
        b"agent catalog fixture"
    );
    add_local(root, &index);
    let missing = failure(
        &ix(root, ["search", "--offline"]),
        Outcome::Refused,
        "offline_catalog_cache_miss",
    );
    assert_eq!(missing["subject"], "fixture");
    let refreshed = result(&ix(
        root,
        ["marketplace", "refresh", "--source", "fixture", "--json"],
    ));
    assert_eq!(refreshed[0]["origin"], "fetched");
    add_private(root);
    let partial = ix(root, ["search", "meter", "--json"]);
    assert_eq!(
        partial.status.code(),
        Some(i32::from(Outcome::Partial.code()))
    );
    let rows: Value = serde_json::from_slice(&partial.stdout).expect("partial JSON result");
    let diagnostic: Value =
        serde_json::from_slice(&partial.stderr).expect("private source failure");
    assert_eq!(rows[0]["source"], "fixture");
    assert_eq!(diagnostic["kind"], "catalog_credential_unavailable");
    success(&ix(root, ["marketplace", "remove", "private"]));
    fs::remove_file(index).expect("remove only the fixture index");
    let direct = result(&ix(root, ["search", "meter", "--offline", "--json"]));
    let nested = result(&ix(
        root,
        ["marketplace", "search", "meter", "--offline", "--json"],
    ));
    for rows in [&direct, &nested] {
        assert_eq!(rows.as_array().expect("discovery rows").len(), 2);
        assert_eq!(rows[0]["name"], "meter");
        assert_eq!(rows[0]["publisher"], "alpha");
        assert_eq!(rows[0]["version"], "2.0.0");
        assert_eq!(rows[0]["origin"], "cached");
    }
    failure(
        &ix(root, ["search", "--offline", "--refresh"]),
        Outcome::Invalid,
        "offline_catalog_refresh",
    );
    failure(
        &ix(root, ["marketplace", "refresh", "--offline"]),
        Outcome::Invalid,
        "offline_catalog_refresh",
    );
    success(&ix(root, ["marketplace", "remove", "fixture"]));
    assert_eq!(
        result(&ix(root, ["search", "--offline", "--json"])),
        serde_json::json!([])
    );
}

#[trace("FR-186-AC-1", "FR-186-AC-3", "FR-186-AC-4")]
#[test]
fn an_unpublished_official_catalog_is_skipped_with_one_note() {
    let directory = tempdir().expect("publisher directory");
    let config = tempdir().expect("user root");
    let root = config.path();
    let index = directory.path().join(INDEX_FILENAME);
    fs::write(&index, INDEX).expect("fixture index");
    let ids = |setting| {
        let listed = result(&ix_with(root, setting, ["marketplace", "list", "--json"]));
        let sources = listed.as_array().expect("source list").clone();
        sources
            .iter()
            .map(|source| source["id"].as_str().expect("source ID").to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids("on"), ["official"]);
    assert_eq!(ids("off"), [] as [&str; 0]);
    add_local(root, &index);
    assert_eq!(ids("on"), ["official", "fixture"]);
    success(&ix(root, ["marketplace", "refresh"]));

    let search = ["search", "meter", "--offline", "--json"];
    let found = ix_with(root, "on", search);
    assert!(found.status.success(), "{found:?}");
    // The two searches can run in different seconds.
    let without_age = |mut rows: Value| {
        for row in rows.as_array_mut().expect("rows") {
            let age = row.as_object_mut().expect("row").remove("age_seconds");
            assert!(age.is_some_and(|age| age.is_u64()));
        }
        rows
    };
    let rows: Value = serde_json::from_slice(&found.stdout).expect("JSON rows");
    assert_eq!(without_age(rows), without_age(result(&ix(root, search))));
    let note: Value = serde_json::from_slice(&found.stderr).expect("one note");
    assert_eq!(note["kind"], "catalog_source_skipped");
    assert_eq!(note["subject"], "official");

    failure(
        &ix_with(root, "on", ["search", "--source", "official", "--offline"]),
        Outcome::Refused,
        "offline_catalog_cache_miss",
    );
    failure(
        &ix_with(root, "no", ["marketplace", "list"]),
        Outcome::Invalid,
        "catalog_source_invalid",
    );
}

/// The published directory behind the address of the official index and its GitHub release.
struct Published(PathBuf);

/// The official address with or without a published index, which records its package requests.
struct Recorded {
    published: Option<Published>,
    packages: Mutex<Vec<String>>,
}

impl CatalogFetcher for Recorded {
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        match &self.published {
            Some(published) => published.fetch(source),
            None => Err(CatalogError::new(
                CatalogErrorCode::SourceUnpublished,
                "no published index",
            )),
        }
    }
}

impl PackageFetcher for Recorded {
    fn fetch_package(
        &self,
        source: &CatalogSource,
        location: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        self.packages
            .lock()
            .expect("package requests")
            .push(location.as_str().to_owned());
        self.published
            .as_ref()
            .expect("a package request without a published index")
            .fetch_package(source, location, limit)
    }

    fn fetch_release_asset(
        &self,
        release: &PackageRelease,
        name: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        self.packages
            .lock()
            .expect("package requests")
            .push(format!(
                "{}@{}/{}",
                release.repository(),
                release.tag(),
                name.as_str()
            ));
        self.published
            .as_ref()
            .expect("a package request without a published index")
            .fetch_release_asset(release, name, limit)
    }
}

impl CatalogFetcher for Published {
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        let SourceLocation::Official { endpoint } = source.location() else {
            panic!("only the official source is contacted");
        };
        assert_eq!(endpoint.as_str(), OFFICIAL_INDEX_URL);
        Ok(fs::read(self.0.join(INDEX_FILENAME)).expect("published index"))
    }
}

impl PackageFetcher for Published {
    fn fetch_package(
        &self,
        source: &CatalogSource,
        location: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        assert_eq!(source.id().as_str(), "official");
        Ok(fs::read(self.0.join(location.as_str())).expect("published package"))
    }

    fn fetch_release_asset(
        &self,
        _: &PackageRelease,
        name: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        Ok(fs::read(self.0.join("release").join(name.as_str())).expect("release asset"))
    }
}

/// Publish a command that prints one setting and one credential variable.
#[cfg(unix)]
fn publish_command(directory: &Path, name: &str) {
    publish_as(directory, "agent-ix", name);
}

#[cfg(unix)]
fn command_manifest(publisher: &str, name: &str) -> String {
    format!(
        r#"
        manifest_version = 1
        id = "{publisher}/{name}"
        version = "1.0.0"
        [compatibility]
        host = "*"
        [[commands]]
        root = "{name}"
        routes = [
          {{ path = [], help = "Run", executable = {{ entrypoint = "bin/run", mode = "passthrough" }} }},
        ]
    "#
    )
}

#[cfg(unix)]
fn publish_as(directory: &Path, publisher: &str, name: &str) {
    let manifest = command_manifest(publisher, name);
    let program = b"#!/bin/sh\necho \"schemas=$IX_SCHEMA_PATH token=$GITHUB_TOKEN\"\n";
    package::publish_files(directory, &manifest, &[("bin/run", program, 0o500)], &[])
        .expect("publish");
}

#[cfg(unix)]
fn assert_planned_review(plan: &ix_marketplace::lifecycle::InstallPlan) {
    for request in plan.requests() {
        if request.identity.module.publisher() == "copper"
            && request.identity.module.name() == "meter"
        {
            assert_eq!(
                request.identity.origin(),
                ix_marketplace::ModuleOrigin::Community
            );
            assert_eq!(
                plan.review(&request.identity.module)
                    .expect("selected review")
                    .reviewer,
                "Alice"
            );
        }
    }
}

/// Read the official index into the cache.
#[cfg(unix)]
fn cache_official(cache: &CatalogCache, published: &Published) {
    let source = CatalogSource::official().expect("official");
    let report = Marketplace::try_new([source], cache.clone(), Shared(published))
        .expect("marketplace")
        .search(SearchRequest {
            query: None,
            source: None,
            mode: SearchMode::Refresh,
            now: 1,
        })
        .expect("search");
    assert!(report.failures.is_empty(), "{:?}", report.failures);
}

/// Resolve `names` from the official source with a new index read and install them online.
#[cfg(unix)]
fn install_online<F: PackageFetcher>(
    root: &Path,
    cache: &CatalogCache,
    fetcher: &F,
    names: &[&str],
) -> Result<(), ix_marketplace::lifecycle::LifecycleError> {
    install_online_approved(root, cache, fetcher, names, None)
}

/// Install as an operator at a terminal does, or only with the approval of `release` in advance.
#[cfg(unix)]
fn install_online_approved<F: PackageFetcher>(
    root: &Path,
    cache: &CatalogCache,
    fetcher: &F,
    names: &[&str],
    release: Option<&str>,
) -> Result<(), ix_marketplace::lifecycle::LifecycleError> {
    let sources = [CatalogSource::official().expect("official")];
    let platform = TargetPlatform::try_new(&format!("{OS}/{ARCH}")).expect("platform");
    let scope = InstallScope::user(root).expect("scope");
    let roots = names
        .iter()
        .map(|selector| {
            let (publisher, name) =
                selector
                    .split_once('/')
                    .map_or((None, *selector), |(publisher, name)| {
                        (
                            Some(
                                ix_marketplace::PublisherId::try_new(publisher).expect("publisher"),
                            ),
                            name,
                        )
                    });
            ModuleRequest {
                name: ModuleName::try_new(name).expect("name"),
                publisher,
                version: "*".parse().expect("requirement"),
                source: None,
            }
        })
        .collect::<Vec<_>>();
    let resolution = Marketplace::try_new(sources.to_vec(), cache.clone(), Shared(fetcher))
        .expect("marketplace")
        .resolve(
            ResolutionRequest {
                scope: &scope,
                platform: &platform,
                roots: &roots,
                pins: &[],
            },
            SearchMode::Refresh,
            1,
        )
        .expect("resolve");
    let artifacts = CatalogArtifacts::new(
        &sources,
        cache,
        fetcher,
        ArtifactLimits::default(),
        ArtifactAccess::Online,
    );
    let authority = AuthorityStore::new(&scope);
    let admission = CanonicalAdmission::new(
        env!("CARGO_PKG_VERSION").parse().expect("host version"),
        platform.clone(),
        BTreeSet::new(),
    )
    .with_reserved_routes(
        [(
            vec!["board".to_owned()],
            ix_marketplace::ModuleId::try_new("agent-ix", "board").expect("owner"),
        )]
        .into(),
    )
    .with_tool_roots(["board".to_owned()].into());
    let reserved = BTreeSet::new();
    let installer = Installer::new(
        scope.clone(),
        &artifacts,
        &authority,
        Some(&admission),
        &reserved,
        ArtifactLimits::default(),
    )
    .expect("installer");
    let plan = installer
        .plan(resolution.into_lock(), true, None)
        .expect("plan");
    assert_planned_review(&plan);
    let encoded = plan.lock().encode().expect("encode");
    let replay = ix_marketplace::ResolutionLock::decode(&encoded, &scope).expect("decode");
    let plan = installer.plan(replay, true, None).expect("replay");
    let approved = match release {
        Some(release) => {
            installer.approved_in_advance(&plan, &release.parse().expect("release"))?
        }
        None => true,
    };
    let approval = plan.authorize(|_| approved)?;
    authority.trust_install(&plan, &approval)?;
    installer
        .install(
            &plan,
            &approval,
            None,
            ArtifactAccess::Online,
            &Uninterrupted,
        )
        .map(|_| ())
}

#[cfg(unix)]
#[trace("FR-202-AC-4")]
#[test]
fn an_outside_module_in_the_official_catalog_cannot_take_a_first_party_root() {
    let directory = tempdir().expect("published directory");
    publish_as(directory.path(), "copper", "board");
    let path = directory.path().join(INDEX_FILENAME);
    let mut index: Value = serde_json::from_slice(&fs::read(&path).expect("index")).expect("JSON");
    index["publishers"] = json!([{"name":"copper","repository":"https://example.org/copper"}]);
    index["entries"][0]["publisher"] = json!("copper");
    fs::write(&path, index.to_string()).expect("publish");
    let root = tempdir().expect("fresh install");
    let cache = CatalogCache::new(root.path().join("cache/marketplace"));
    let refusal = install_online(
        root.path(),
        &cache,
        &Published(directory.path().to_owned()),
        &["copper/board"],
    )
    .expect_err("reserved root");
    assert_eq!(
        refusal.code(),
        ix_marketplace::lifecycle::LifecycleCode::AdmissionRejected
    );
    let listing = result(&ix_with(root.path(), "off", ["modules", "--json"]));
    assert_eq!(listing, json!([]));
}

/// Publish one module name under two publishers with different artifacts.
#[cfg(unix)]
fn publish_two_meters(published: &Path) {
    publish_as(published, "copper", "meter");
    let file = published.join(INDEX_FILENAME);
    let mut index: Value = serde_json::from_slice(&fs::read(&file).expect("index")).expect("JSON");
    index["publishers"] = json!([{"name":"copper","repository":"https://example.org/copper"}]);
    index["entries"][0]["review"] = json!({"reviewer":"Bob","date":"2026-11-10"});
    let mut other = index["entries"][0].clone();
    other["publisher"] = json!("copper");
    other["review"] = json!({"reviewer":"Alice","date":"2026-11-11"});
    index["entries"][0]["release"]["artifacts"][0]["digest"] =
        json!(format!("sha256:{}", "0".repeat(64)));
    index["entries"]
        .as_array_mut()
        .expect("entries")
        .push(other);
    fs::write(file, index.to_string()).expect("publish index");
}

/// Require the community listing of `copper/meter` in text and JSON.
#[cfg(unix)]
fn assert_community_search(root: &Path) {
    let rows = result(&ix_with(
        root,
        "on",
        ["search", "copper/meter", "--offline", "--json"],
    ));
    assert_eq!(rows[0]["publisher"], "copper");
    assert_eq!(rows[0]["party"], "community");
    assert_eq!(rows[0]["review"]["reviewer"], "Alice");
    let text = ix_with(root, "on", ["search", "copper/meter", "--offline"]);
    success(&text);
    let report = String::from_utf8_lossy(&text.stdout);
    assert!(
        report.contains("community") && report.contains("Alice"),
        "{report}"
    );
}

#[cfg(unix)]
#[trace("FR-202-AC-1", "FR-202-AC-4", "FR-072-AC-7")]
#[test]
fn community_provenance_appears_in_an_offline_search() {
    let published = tempdir().expect("published directory");
    publish_two_meters(published.path());
    let root = tempdir().expect("root");
    let cache = CatalogCache::new(root.path().join("cache/marketplace"));
    cache_official(&cache, &Published(published.path().to_owned()));
    assert_community_search(root.path());
}

#[cfg(unix)]
#[trace("FR-202-AC-1", "FR-202-AC-4", "FR-072-AC-7")]
#[test]
fn community_provenance_survives_selection_and_offline_listing() {
    let published = tempdir().expect("published directory");
    publish_two_meters(published.path());
    let root = tempdir().expect("root");
    let cache = CatalogCache::new(root.path().join("cache/marketplace"));
    install_online(
        root.path(),
        &cache,
        &Published(published.path().to_owned()),
        &["copper/meter"],
    )
    .expect("install");
    assert_community_search(root.path());
    fs::remove_file(published.path().join(INDEX_FILENAME)).expect("remove remote index");
    let listed = result(&ix_with(root.path(), "off", ["modules", "--json"]));
    assert_eq!(listed[0]["artifact"]["module"], "copper/meter");
    assert_eq!(listed[0]["artifact"]["source"], "official");
    assert_eq!(listed[0]["party"], "community");
    assert_eq!(listed[0]["review"]["reviewer"], "Alice");
    let text = ix_with(root.path(), "off", ["modules"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("community, reviewed by Alice"));
}

/// Lends one fetcher to the marketplace while the artifact reader uses it too.
#[cfg(unix)]
struct Shared<'a, F>(&'a F);

#[cfg(unix)]
impl<F: CatalogFetcher> CatalogFetcher for Shared<'_, F> {
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        self.0.fetch(source)
    }
}

#[cfg(unix)]
#[trace("FR-116-AC-4", "FR-187-AC-1")]
#[test]
fn an_online_install_requests_only_what_the_bundled_catalog_lacks() {
    let bundle = tempdir().expect("bundled catalog");
    publish_command(bundle.path(), "quire");
    let published = tempdir().expect("published directory");
    publish_command(published.path(), "quire");
    publish_command(published.path(), "quoin");

    for (index, names, requested) in [
        (None, &["quire"][..], &[][..]),
        (
            Some(Published(published.path().to_owned())),
            &["quire", "quoin"],
            &["quoin-1.0.0.tar"],
        ),
    ] {
        let root = tempdir().expect("user root");
        let cache =
            CatalogCache::new(root.path().join("cache/marketplace")).with_bundle(bundle.path());
        let fetcher = Recorded {
            published: index,
            packages: Mutex::default(),
        };
        install_online(root.path(), &cache, &fetcher, names).expect("install");
        assert_eq!(
            *fetcher.packages.lock().expect("package requests"),
            requested
        );
        let modules = result(&ix_with(root.path(), "on", ["modules", "--json"]));
        let installed = modules
            .as_array()
            .expect("modules")
            .iter()
            .map(|module| module["artifact"]["module"].as_str().expect("module ID"))
            .collect::<Vec<_>>();
        let expected = names
            .iter()
            .map(|name| format!("agent-ix/{name}"))
            .collect::<Vec<_>>();
        assert_eq!(installed, expected);
    }
}

#[cfg(unix)]
#[trace("FR-187-AC-2", "FR-060-AC-11")]
#[test]
fn an_online_approval_in_advance_covers_only_the_bundled_artifacts() {
    let bundle = tempdir().expect("bundled catalog");
    publish_command(bundle.path(), "quire");
    let same = tempdir().expect("published directory");
    publish_command(same.path(), "quire");
    // The network catalog lists other content as the same version.
    let other = tempdir().expect("published directory");
    let manifest = command_manifest("agent-ix", "quire");
    package::publish_files(
        other.path(),
        &manifest,
        &[("bin/run", b"#!/bin/sh\n", 0o500)],
        &[],
    )
    .expect("publish");

    let served = |directory: &TempDir| Some(Published(directory.path().to_owned()));
    for (published, installs) in [(None, true), (served(&same), true), (served(&other), false)] {
        let root = tempdir().expect("user root");
        let cache =
            CatalogCache::new(root.path().join("cache/marketplace")).with_bundle(bundle.path());
        let fetcher = Recorded {
            published,
            packages: Mutex::default(),
        };
        let release = Some("agent-ix/quire@1.0.0");
        let refusal = install_online_approved(root.path(), &cache, &fetcher, &["quire"], release)
            .err()
            .map(|error| error.code());
        assert_eq!(
            refusal,
            (!installs).then_some(ix_marketplace::lifecycle::LifecycleCode::ApprovalRequired)
        );
        let requested = fetcher.packages.lock().expect("package requests");
        assert!(requested.is_empty(), "{requested:?}");
        let modules = result(&ix_with(root.path(), "on", ["modules", "--json"]));
        assert_eq!(
            modules.as_array().map(Vec::len),
            Some(usize::from(installs))
        );
        let authority = result(&ix_with(
            root.path(),
            "on",
            ["modules", "authority", "--json"],
        ));
        let trust = authority["trust"].as_array().map(Vec::len);
        assert_eq!(trust, Some(usize::from(installs)));
    }
}

/// Publish a command through a source list whose package is in a GitHub release.
#[cfg(unix)]
fn publish_release(directory: &Path, name: &str) {
    let release = directory.join("release");
    fs::create_dir(&release).expect("release directory");
    publish_command(&release, name);
    let index = fs::read(release.join(INDEX_FILENAME)).expect("package index");
    let index: Value = serde_json::from_slice(&index).expect("JSON index");
    let entry = &index["entries"][0];
    let list = directory.join("catalog.json");
    let source = json!({"plugins": [{
        "group": "tools", "description": "Runs.", "repo": format!("agent-ix/{name}"),
        "ix": {"module": name, "published": {
            "version": entry["version"], "release": entry["release"],
        }},
    }]});
    fs::write(&list, source.to_string()).expect("source list");
    let config = tempdir().expect("user root");
    success(&ix(
        config.path(),
        [
            OsStr::new("marketplace"),
            OsStr::new("index"),
            list.as_os_str(),
            OsStr::new("--output-dir"),
            directory.as_os_str(),
            OsStr::new("--from-source-list"),
        ],
    ));
}

#[cfg(unix)]
#[trace("FR-116-AC-5", "FR-116-AC-7", "FR-186-AC-7")]
#[test]
fn a_source_list_release_installs_from_its_github_release_and_runs() {
    let published = tempdir().expect("published directory");
    publish_release(published.path(), "quire");
    // A distribution that bundles the same index needs no request for a package that it holds.
    let bundle = tempdir().expect("bundled catalog");
    for file in [INDEX_FILENAME, "quire-1.0.0.tar"] {
        let directory = if file == INDEX_FILENAME {
            ""
        } else {
            "release"
        };
        fs::copy(
            published.path().join(directory).join(file),
            bundle.path().join(file),
        )
        .expect("bundle");
    }
    for (bundled, requested) in [
        (false, &["agent-ix/quire@v1.0.0/quire-1.0.0.tar"][..]),
        (true, &[]),
    ] {
        let root = tempdir().expect("user root");
        let mut cache = CatalogCache::new(root.path().join("cache/marketplace"));
        if bundled {
            cache = cache.with_bundle(bundle.path());
        }
        let fetcher = Recorded {
            published: Some(Published(published.path().to_owned())),
            packages: Mutex::default(),
        };
        install_online(root.path(), &cache, &fetcher, &["quire"]).expect("install");
        assert_eq!(
            *fetcher.packages.lock().expect("package requests"),
            requested
        );
        let output = ix_with(root.path(), "on", ["quire"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"schemas= token=\n");
    }
}

#[cfg(unix)]
#[trace("FR-116-AC-5", "FR-116-AC-7", "FR-186-AC-7")]
#[test]
fn a_release_of_another_publisher_installs_from_its_listed_repository_and_runs() {
    let published = tempdir().expect("published directory");
    let release = published.path().join("release");
    fs::create_dir(&release).expect("release directory");
    publish_as(&release, "acme", "hello");
    let index: Value =
        serde_json::from_slice(&fs::read(release.join(INDEX_FILENAME)).expect("packaged index"))
            .expect("JSON");
    let entry = &index["entries"][0];
    let list = published.path().join("catalog.json");
    let write = |entry_packages: Option<Value>| {
        let mut module = json!({
            "name": "hello", "group": "Community", "description": "Greets.",
            "ix": {"module": "hello", "publisher": "acme", "published": {
                "version": entry["version"], "release": entry["release"],
                "review": {"reviewer": "A. Reviewer", "date": "2027-01-15"},
            }},
        });
        if let Some(packages) = entry_packages {
            module["packages"] = packages;
        }
        let source = json!({
            "plugins": [], "modules": [module],
            "publishers": [
                {"name": "acme", "repository": "https://github.com/acme-org/ix-modules"},
            ],
        });
        fs::write(&list, source.to_string()).expect("source list");
        let config = tempdir().expect("user root");
        ix(
            config.path(),
            [
                OsStr::new("marketplace"),
                OsStr::new("index"),
                list.as_os_str(),
                OsStr::new("--output-dir"),
                published.path().as_os_str(),
                OsStr::new("--from-source-list"),
            ],
        )
    };
    // The entry cannot choose the repository, also when it names the listed one.
    let packages = json!({"repository": "acme-org/ix-modules", "tag": "v1.0.0"});
    let refused = write(Some(packages));
    assert!(!refused.status.success(), "{refused:?}");
    assert!(!published.path().join(INDEX_FILENAME).exists());
    success(&write(None));

    let root = tempdir().expect("user root");
    let cache = CatalogCache::new(root.path().join("cache/marketplace"));
    let fetcher = Recorded {
        published: Some(Published(published.path().to_owned())),
        packages: Mutex::default(),
    };
    install_online(root.path(), &cache, &fetcher, &["acme/hello"]).expect("install");
    assert_eq!(
        *fetcher.packages.lock().expect("package requests"),
        ["acme-org/ix-modules@v1.0.0/hello-1.0.0.tar"]
    );
    let output = ix_with(root.path(), "on", ["hello"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"schemas= token=\n");
}

/// An index that names a real GitHub release, read over the native transport.
struct Live(NativeFetcher<'static>);

impl CatalogFetcher for Live {
    fn fetch(&self, _: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        let digest = "sha256:51b8121a78cbebbc4586ab1919a8e3ca9fb85bde86afe7d92f7dd4da19a68e2c";
        let index = json!({"schema_version": 1, "publisher": "agent-ix", "entries": [{
            "name": "quire", "version": "0.60.0", "contributions": ["command"],
            "release": {
                "packages": {"repository": "agent-ix/quire-cli", "tag": "v0.60.0"},
                "artifacts": [{"platform": "linux/x86_64", "digest": digest,
                               "location": "quire-0.60.0-linux-x86_64.tar"}],
                "dependencies": [],
                "contributions": [{"key": {"kind": "command", "name": "quire"}, "members": []}],
            },
        }]});
        Ok(index.to_string().into_bytes())
    }
}

impl PackageFetcher for Live {
    fn fetch_package(
        &self,
        _: &CatalogSource,
        _: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        panic!("the package is in a GitHub release")
    }

    fn fetch_release_asset(
        &self,
        release: &PackageRelease,
        name: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        self.0.fetch_release_asset(release, name, limit)
    }
}

/// Run with `-- --ignored` on a computer with network access.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[trace("FR-116-AC-5")]
#[test]
#[ignore = "downloads Quire 0.60.0 from GitHub"]
fn a_public_github_release_installs_and_runs() {
    let root = tempdir().expect("user root");
    let cache = CatalogCache::new(root.path().join("cache/marketplace"));
    install_online(root.path(), &cache, &Live(NativeFetcher::new()), &["quire"]).expect("install");
    let output = ix_with(root.path(), "on", ["quire", "--version"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.starts_with(b"quire 0.60.0"), "{output:?}");
}

#[cfg(unix)]
#[trace("FR-186-AC-1", "FR-202-AC-1")]
#[test]
fn a_fresh_root_lists_and_searches_the_official_source() {
    let published = tempdir().expect("published directory");
    publish_command(published.path(), "quire");

    // The host itself supplies the source. Nothing is registered.
    let root = tempdir().expect("user root");
    let listed = result(&ix_with(
        root.path(),
        "on",
        ["marketplace", "list", "--json"],
    ));
    let sources: Vec<CatalogSource> = serde_json::from_value(listed).expect("sources");
    assert_eq!(sources, [CatalogSource::official().expect("official")]);

    let cache = CatalogCache::new(root.path().join("cache/marketplace"));
    cache_official(&cache, &Published(published.path().to_owned()));
    let found = result(&ix_with(
        root.path(),
        "on",
        ["search", "quire", "--offline", "--json"],
    ));
    assert_eq!(found[0]["source"], "official");
    assert_eq!(found[0]["party"], "first_party");
    assert_eq!(found[0]["review"], Value::Null);
}

#[cfg(unix)]
#[trace("FR-186-AC-1", "FR-201-AC-2")]
#[test]
fn a_fresh_root_installs_and_runs_a_first_party_module() {
    let published = tempdir().expect("published directory");
    publish_command(published.path(), "quire");
    let root = tempdir().expect("user root");
    let cache = CatalogCache::new(root.path().join("cache/marketplace"));
    install_online(
        root.path(),
        &cache,
        &Published(published.path().to_owned()),
        &["quire"],
    )
    .expect("install");
    let modules = result(&ix_with(root.path(), "on", ["modules", "--json"]));
    assert_eq!(modules[0]["artifact"]["source"], "official");
    assert_eq!(modules[0]["ineligible"], Value::Null);

    // Only this source makes the module a first-party one, so its settings pass.
    let output = Command::new(HOST)
        .env("IX_OFFICIAL_CATALOG", "on")
        .env("IX_SCHEMA_PATH", "/schemas")
        .env("GITHUB_TOKEN", "sentinel")
        .arg("--config-root")
        .arg(root.path())
        .arg("quire")
        .output()
        .expect("run the module");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"schemas=/schemas token=\n");
}

#[trace("FR-186-AC-2", "FR-186-AC-7")]
#[test]
fn a_source_list_supplies_the_index_and_a_malformed_list_preserves_it() {
    let directory = tempdir().expect("publisher directory");
    let config = tempdir().expect("user root");
    let list = directory.path().join("catalog.json");
    let release = json!({
        "artifacts": [{"platform": "linux/x86_64", "digest": format!("sha256:{}", "a".repeat(64)),
                       "location": "tool.tar"}],
        "dependencies": [],
        "contributions": [{"key": {"kind": "command", "name": "meter"}, "members": []}],
    });
    let source = json!({
        "marketplace": {"ignored": true},
        "plugins": [
            {"name": "meter-plugin", "group": "tools", "description": "Reads a meter.",
             "keywords": ["ignored"], "repo": "agent-ix/meter",
             "ix": {"module": "meter", "published": {"version": "1.2.3", "release": release}}},
            {"name": "draft", "group": "tools", "description": "Has no release.",
             "ix": {"module": "draft"}},
            {"name": "plain", "group": "tools", "description": "Is no module."},
        ],
        "modules": [
            {"name": "scale", "group": "sets", "description": "Weighs.",
             "packages": {"repository": "agent-ix/ix-cli", "tag": "scale-2"},
             "ix": {"module": "scale", "published": {"version": "2.0.0", "release": release}}},
        ],
    });
    let generate = |list: &Path| {
        ix(
            config.path(),
            [
                OsStr::new("marketplace"),
                OsStr::new("index"),
                list.as_os_str(),
                OsStr::new("--output-dir"),
                directory.path().as_os_str(),
                OsStr::new("--from-source-list"),
            ],
        )
    };
    fs::write(&list, source.to_string()).expect("source list");
    success(&generate(&list));
    let index = directory.path().join(INDEX_FILENAME);
    let written = fs::read(&index).expect("index");
    let decoded = CatalogIndex::decode(&written).expect("valid index");
    assert_eq!(decoded.publisher().as_str(), "agent-ix");
    let document: Value = serde_json::from_slice(&written).expect("JSON index");
    let entries = document["entries"].as_array().expect("entries");
    let rows: Vec<_> = entries
        .iter()
        .map(|entry| {
            assert_eq!(entry["release"]["artifacts"], release["artifacts"]);
            assert_eq!(entry["release"]["contributions"][0]["key"]["name"], "meter");
            ["name", "version", "group", "description"].map(|key| entry[key].as_str().expect(key))
        })
        .collect();
    assert_eq!(
        rows,
        [
            ["meter", "1.2.3", "tools", "Reads a meter."],
            ["scale", "2.0.0", "sets", "Weighs."],
        ]
    );
    let packages: Vec<_> = entries
        .iter()
        .map(|entry| &entry["release"]["packages"])
        .collect();
    let meter = json!({"repository": "agent-ix/meter", "tag": "v1.2.3"});
    let scale = json!({"repository": "agent-ix/ix-cli", "tag": "scale-2"});
    assert_eq!(packages, [&meter, &scale]);

    let mut without_group = source.clone();
    without_group["plugins"][0]
        .as_object_mut()
        .expect("entry")
        .remove("group");
    let mut without_digest = source;
    without_digest["plugins"][0]["ix"]["published"]["release"]["artifacts"][0]
        .as_object_mut()
        .expect("artifact")
        .remove("digest");
    for malformed in [
        "{".to_owned(),
        without_group.to_string(),
        without_digest.to_string(),
    ] {
        fs::write(&list, malformed).expect("malformed list");
        failure(&generate(&list), Outcome::Refused, "catalog_index_invalid");
        assert_eq!(fs::read(&index).expect("previous index"), written);
    }
}
