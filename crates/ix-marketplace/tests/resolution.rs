// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Resolution and lockfile tests through marketplace registrations and real local catalog files.

#![allow(clippy::indexing_slicing, clippy::expect_used, clippy::unwrap_used)]

#[path = "resolution/properties.rs"]
mod properties;

use std::fs;
use std::path::PathBuf;
use std::slice::from_ref;

use ix_marketplace::{
    ApprovedRelease, ArtifactDigest, ArtifactIdentity, CatalogCache, CatalogEntry, CatalogError,
    CatalogErrorCode, CatalogIndex, CatalogRelease, CatalogSource, CatalogSourceId,
    ContributionDeclaration, ContributionKey, ContributionKind, ContributionName, ContributionRef,
    DependencyRequirement, InstallScope, LocalCatalogPath, MAX_RESOLUTION_LOCK_BYTES, Marketplace,
    ModuleId, ModuleName, ModuleRequest, NativeFetcher, PlatformArtifact, PublisherId,
    ResolutionLock, ResolutionRequest, SearchMode, SearchRequest, SourceLocation, TargetPlatform,
    write_index,
};
use ix_module::manifest::ContributionKind as MemberKind;
use ix_trace_rs::trace;
use semver::{Version, VersionReq};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

struct Fixture {
    temp: TempDir,
    state: PathBuf,
    scope: InstallScope,
    platform: TargetPlatform,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempdir().unwrap();
        let state = temp.path().join("state");
        fs::create_dir(&state).unwrap();
        Self {
            scope: InstallScope::user(&state).unwrap(),
            platform: platform("linux/x86_64"),
            temp,
            state,
        }
    }

    fn catalog(&self, source: &str, publisher: &str, entries: Vec<CatalogEntry>) -> CatalogSource {
        let directory = self.temp.path().join(source);
        fs::create_dir_all(&directory).unwrap();
        write_index(
            &directory,
            &CatalogIndex::try_new(publisher_id(publisher), entries).unwrap(),
        )
        .unwrap();
        CatalogSource::new(
            source_id(source),
            publisher_id(publisher),
            SourceLocation::Local {
                path: LocalCatalogPath::try_new(&directory.join("ix-index.json")).unwrap(),
            },
        )
    }

    fn marketplace(&self, sources: &[CatalogSource]) -> Marketplace<NativeFetcher<'static>> {
        Marketplace::try_new(
            sources.iter().cloned(),
            CatalogCache::new(self.temp.path().join("cache")),
            NativeFetcher::new(),
        )
        .unwrap()
    }

    fn resolve(
        &self,
        sources: &[CatalogSource],
        roots: &[ModuleRequest],
        pins: &[ArtifactIdentity],
    ) -> Result<ResolutionLock, CatalogError> {
        self.marketplace(sources)
            .resolve(
                ResolutionRequest {
                    scope: &self.scope,
                    platform: &self.platform,
                    roots,
                    pins,
                },
                SearchMode::Refresh,
                2,
            )
            .map(ix_marketplace::Resolution::into_lock)
    }

    fn directory(&self, name: &str) -> PathBuf {
        let directory = self.temp.path().join(name);
        fs::create_dir(&directory).unwrap();
        directory
    }
}

fn publisher_id(value: &str) -> PublisherId {
    PublisherId::try_new(value).unwrap()
}

fn source_id(value: &str) -> CatalogSourceId {
    CatalogSourceId::try_new(value).unwrap()
}

fn module_name(value: &str) -> ModuleName {
    ModuleName::try_new(value).unwrap()
}

fn id(publisher: &str, name: &str) -> ModuleId {
    ModuleId::try_new(publisher, name).unwrap()
}

fn member(module: ModuleId, kind: MemberKind, name: &str) -> ContributionRef {
    ContributionRef {
        module,
        kind,
        name: name.to_owned(),
    }
}

fn platform(value: &str) -> TargetPlatform {
    TargetPlatform::try_new(value).unwrap()
}

fn digest(digit: char) -> ArtifactDigest {
    ArtifactDigest::try_new(&format!("sha256:{}", digit.to_string().repeat(64))).unwrap()
}

fn root(publisher: Option<&str>, name: &str, version: &str) -> ModuleRequest {
    ModuleRequest {
        publisher: publisher.map(publisher_id),
        name: module_name(name),
        source: None,
        version: version.parse().unwrap(),
    }
}

fn dependency(publisher: &str, name: &str, version: &str) -> DependencyRequirement {
    DependencyRequirement {
        module: id(publisher, name),
        version: version.parse().unwrap(),
        source: None,
    }
}

fn declaration(kind: ContributionKind, name: &str) -> ContributionDeclaration {
    ContributionDeclaration {
        key: ContributionKey {
            kind,
            name: ContributionName::try_new(name).unwrap(),
        },
        members: Vec::new(),
    }
}

fn artifact(target: &str, digit: char) -> PlatformArtifact {
    PlatformArtifact {
        platform: platform(target),
        digest: digest(digit),
        location: None,
    }
}

fn release(dependencies: Vec<DependencyRequirement>) -> CatalogRelease {
    CatalogRelease {
        host: None,
        packages: None,
        artifacts: vec![artifact("linux/x86_64", 'a')],
        dependencies,
        contributions: vec![declaration(ContributionKind::Command, "run")],
    }
}

fn entry(name: &str, version: &str, release: CatalogRelease) -> CatalogEntry {
    let mut kinds: Vec<_> = release
        .contributions
        .iter()
        .map(|item| item.key.kind)
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    CatalogEntry::new(module_name(name), version.parse().unwrap(), kinds).with_release(release)
}

fn pin(source: &str, publisher: &str, name: &str, version: &str, digit: char) -> ArtifactIdentity {
    ArtifactIdentity {
        source: source_id(source),
        module: id(publisher, name),
        version: version.parse().unwrap(),
        platform: platform("linux/x86_64"),
        digest: digest(digit),
    }
}

fn named_release() -> CatalogRelease {
    let mut named = release(vec![
        dependency("tools", "zeta", "^2"),
        dependency("tools", "alpha", "^1"),
    ]);
    named.artifacts.push(artifact("linux/aarch64", 'b'));
    let mut bundle = declaration(ContributionKind::Bundle, "all");
    bundle.members = ["zeta", "alpha"]
        .into_iter()
        .map(|name| member(id("tools", name), MemberKind::Command, "run"))
        .collect();
    named.contributions.push(bundle);
    named
}

fn legacy_entry() -> CatalogEntry {
    CatalogEntry::new(
        module_name("legacy"),
        "1.0.0".parse().unwrap(),
        vec![ContributionKind::Command],
    )
}

#[trace("FR-084-AC-1")]
#[test]
fn optional_release_metadata_extends_discovery_without_changing_legacy_entries() {
    let f = Fixture::new();
    let mut named = named_release();
    named.host = Some("^1.2".parse().unwrap());
    let legacy = legacy_entry();
    let original = entry("new", "1.0.0", named.clone());
    let source = f.catalog("local", "tools", vec![original.clone(), legacy.clone()]);
    let report = f
        .marketplace(&[source])
        .search(SearchRequest {
            query: None,
            source: None,
            mode: SearchMode::Refresh,
            now: 1,
        })
        .unwrap();
    assert!(report.failures.is_empty());
    assert_eq!(
        report
            .rows
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["legacy", "new"]
    );

    named.dependencies.reverse();
    named.artifacts.reverse();
    named.contributions.reverse();
    named.contributions[0].members.reverse();
    let canonical =
        CatalogIndex::try_new(publisher_id("tools"), vec![legacy.clone(), original]).unwrap();
    let permuted = CatalogIndex::try_new(
        publisher_id("tools"),
        vec![entry("new", "1.0.0", named), legacy],
    )
    .unwrap();
    let bytes = serde_json::to_vec(&canonical).unwrap();
    assert_eq!(bytes, serde_json::to_vec(&permuted).unwrap());
    assert_eq!(CatalogIndex::decode(&bytes).unwrap(), canonical);
    assert!(canonical.entries()[0].release().is_none());
    let release = canonical.entries()[1].release().unwrap();
    assert_eq!(release.host, Some("^1.2".parse().unwrap()));
    let encoded = serde_json::to_value(CatalogRelease {
        host: None,
        ..release.clone()
    })
    .unwrap();
    assert!(encoded.get("host").is_none());
}

#[trace("FR-084-AC-2")]
#[test]
fn strict_catalog_release_decode_refuses_invalid_metadata() {
    let index = CatalogIndex::try_new(
        publisher_id("tools"),
        vec![legacy_entry(), entry("new", "1.0.0", named_release())],
    )
    .unwrap();
    let baseline = serde_json::to_value(index).unwrap();
    let invalid = [
        ("/entries/1/release", Value::Null),
        ("/entries/1/release/artifacts", json!([])),
        (
            "/entries/1/release/artifacts/0/platform",
            json!("linux/../x86_64"),
        ),
        ("/entries/1/release/artifacts/0/digest", json!("sha256:bad")),
        (
            "/entries/1/release/artifacts/0",
            baseline["entries"][1]["release"]["artifacts"][1].clone(),
        ),
        ("/entries/1/release/dependencies/0/version", json!("1..2")),
        (
            "/entries/1/release/dependencies/0",
            baseline["entries"][1]["release"]["dependencies"][1].clone(),
        ),
        (
            "/entries/1/release/contributions/0",
            baseline["entries"][1]["release"]["contributions"][1].clone(),
        ),
        (
            "/entries/1/release/contributions/1/members/0/kind",
            json!("bundle"),
        ),
        (
            "/entries/1/release/contributions/1/members/0",
            baseline["entries"][1]["release"]["contributions"][1]["members"][1].clone(),
        ),
        ("/entries/1/contributions", json!(["command"])),
    ];
    for (pointer, replacement) in invalid {
        let mut malformed = baseline.clone();
        *malformed.pointer_mut(pointer).unwrap() = replacement;
        assert_eq!(
            CatalogIndex::decode(&serde_json::to_vec(&malformed).unwrap())
                .unwrap_err()
                .code(),
            CatalogErrorCode::IndexInvalid,
            "invalid release field {pointer}",
        );
    }
    let mut null_source = baseline.clone();
    null_source["entries"][1]["release"]["dependencies"][0]["source"] = Value::Null;
    let mut unknown = baseline;
    unknown["entries"][1]["release"]["artifacts"][0]["verified"] = json!(true);
    for (malformed, field) in [
        (null_source, "null source"),
        (unknown, "unknown artifact field"),
    ] {
        assert_eq!(
            CatalogIndex::decode(&serde_json::to_vec(&malformed).unwrap())
                .unwrap_err()
                .code(),
            CatalogErrorCode::IndexInvalid,
            "invalid release field {field}",
        );
    }
}

#[trace("FR-052-AC-1", "FR-061-AC-1", "FR-085-AC-1")]
#[test]
fn shared_constraints_backtrack_and_permuted_inputs_lock_identical_bytes() {
    let f = Fixture::new();
    let mut first_entries = vec![
        entry(
            "application",
            "2.0.0",
            release(vec![
                dependency("shared", "engine", "^2"),
                dependency("shared", "support", "*"),
            ]),
        ),
        entry(
            "application",
            "1.0.0",
            release(vec![
                dependency("shared", "engine", "^1"),
                dependency("shared", "support", "*"),
            ]),
        ),
        entry(
            "extension",
            "1.0.0",
            release(vec![dependency("shared", "engine", "^1")]),
        ),
    ];
    let mut shared_entries = vec![
        entry("engine", "1.2.0+aaa", release(Vec::new())),
        entry("engine", "1.2.0+bbb", release(Vec::new())),
        entry("engine", "2.0.0", release(Vec::new())),
        entry("support", "1.0.0", release(Vec::new())),
    ];
    let mut roots = [
        root(Some("team"), "extension", "*"),
        root(Some("team"), "application", "*"),
    ];
    let mut previous = None;
    for reverse_entries in [false, true] {
        if reverse_entries {
            first_entries.reverse();
            shared_entries.reverse();
            for entry in &mut first_entries {
                let mut metadata = entry.release().unwrap().clone();
                metadata.dependencies.reverse();
                *entry = entry.clone().with_release(metadata);
            }
        }
        let mut sources = [
            f.catalog("team-source", "team", first_entries.clone()),
            f.catalog("shared-source", "shared", shared_entries.clone()),
        ];
        for _ in 0..2 {
            for _ in 0..2 {
                let lock = f.resolve(&sources, &roots, &[]).unwrap();
                let selected: Vec<_> = lock
                    .artifacts()
                    .iter()
                    .map(|item| {
                        let identity = item.identity();
                        (identity.module.name(), identity.version.to_string())
                    })
                    .collect();
                assert_eq!(
                    selected,
                    [
                        ("engine", "1.2.0+aaa".to_string()),
                        ("support", "1.0.0".to_string()),
                        ("application", "1.0.0".to_string()),
                        ("extension", "1.0.0".to_string()),
                    ]
                );
                let bytes = lock.encode().unwrap();
                if let Some(previous) = &previous {
                    assert_eq!(&bytes, previous);
                }
                previous = Some(bytes);
                roots.reverse();
            }
            sources.reverse();
        }
    }
    assert_eq!(fs::read_dir(&f.state).unwrap().count(), 0);
}

#[trace("FR-085-AC-2")]
#[test]
fn source_and_pin_constraints_precede_version_selection() {
    let f = Fixture::new();
    let shared = |version| entry("tool", version, release(Vec::new()));
    let sources = [
        f.catalog(
            "first",
            "vendor",
            vec![shared("1.0.0"), shared("1.0.0+build")],
        ),
        f.catalog("second", "vendor", vec![shared("2.0.0")]),
        f.catalog("third", "other", vec![shared("3.0.0")]),
    ];
    let mut request = root(None, "tool", "*");
    assert_eq!(
        f.resolve(&sources, &[request.clone()], &[])
            .unwrap_err()
            .code(),
        CatalogErrorCode::ModuleAmbiguous,
    );
    request.publisher = Some(publisher_id("vendor"));
    request.version = "^2".parse().unwrap();
    assert_eq!(
        f.resolve(&sources, &[request.clone()], &[])
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionConflict,
        "a version requirement must never resolve source ambiguity",
    );

    request.version = VersionReq::STAR;
    let exact = pin("first", "vendor", "tool", "1.0.0+build", 'a');
    let pinned = f
        .resolve(
            &sources,
            &[request.clone()],
            &[exact.clone(), exact.clone()],
        )
        .unwrap();
    assert_eq!(pinned.artifacts()[0].identity(), &exact);
    request.source = Some(source_id("second"));
    let explicit = f.resolve(&sources, &[request.clone()], &[]).unwrap();
    assert_eq!(
        explicit.artifacts()[0].identity().source,
        source_id("second")
    );
    assert_eq!(
        f.resolve(&sources, from_ref(&request), from_ref(&exact))
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionConflict,
    );
    assert_eq!(
        f.resolve(
            &sources,
            &[request],
            &[pin("second", "vendor", "tool", "2.0.0", 'a'), exact]
        )
        .unwrap_err()
        .code(),
        CatalogErrorCode::ResolutionConflict,
    );
    assert_eq!(
        f.resolve(&sources, &[root(None, "absent", "*")], &[])
            .unwrap_err()
            .code(),
        CatalogErrorCode::ModuleMissing,
    );

    fs::remove_file(f.temp.path().join("cache/third.json")).unwrap();
    let market = f.marketplace(&sources);
    let roots = [root(Some("vendor"), "tool", "*")];
    let outcome = market
        .resolve(
            ResolutionRequest {
                scope: &f.scope,
                platform: &f.platform,
                roots: &roots,
                pins: &[],
            },
            SearchMode::Offline,
            3,
        )
        .unwrap_err();
    assert_eq!(outcome.code(), CatalogErrorCode::OfflineCacheMiss);
    assert_eq!(outcome.context()["source"], "third");
    assert!(!f.temp.path().join("cache/third.json").exists());
}

#[trace("FR-085-AC-2")]
#[test]
fn a_dependency_can_supply_an_explicit_source_for_an_ambiguous_qualified_root() {
    let f = Fixture::new();
    let mut selected_source = dependency("vendor", "tool", "*");
    selected_source.source = Some(source_id("second"));
    let sources = [
        f.catalog(
            "first",
            "vendor",
            vec![entry("tool", "2.0.0", release(Vec::new()))],
        ),
        f.catalog(
            "second",
            "vendor",
            vec![entry("tool", "1.0.0", release(Vec::new()))],
        ),
        f.catalog(
            "third",
            "zeta",
            vec![entry("app", "1.0.0", release(vec![selected_source]))],
        ),
    ];
    let roots = [
        root(Some("vendor"), "tool", "*"),
        root(Some("zeta"), "app", "*"),
    ];
    let lock = f.resolve(&sources, &roots, &[]).unwrap();
    assert_eq!(lock.artifacts()[0].identity().source, source_id("second"));
}

#[trace("FR-052-AC-1", "FR-061-AC-1", "FR-085-AC-3")]
#[test]
fn candidate_failures_and_cycles_have_distinct_codes_and_no_install_writes() {
    let f = Fixture::new();
    let cycle = release(vec![dependency("team", "back", "*")]);
    let mut arm = release(Vec::new());
    arm.artifacts = vec![artifact("linux/aarch64", 'b')];
    let sources = [f.catalog(
        "team-source",
        "team",
        vec![
            entry("app", "2.0.0", cycle),
            entry("app", "1.0.0", release(Vec::new())),
            entry(
                "back",
                "1.0.0",
                release(vec![dependency("team", "app", "*")]),
            ),
            entry("arm", "1.0.0", arm),
            entry(
                "first",
                "1.0.0",
                release(vec![dependency("team", "app", "^1")]),
            ),
            entry(
                "second",
                "1.0.0",
                release(vec![dependency("team", "app", "^2")]),
            ),
        ],
    )];
    let cases = [
        (
            vec![root(None, "app", "^2")],
            CatalogErrorCode::DependencyCycle,
        ),
        (
            vec![root(None, "app", "^3")],
            CatalogErrorCode::IncompatibleCandidate,
        ),
        (
            vec![root(None, "arm", "*")],
            CatalogErrorCode::IncompatibleCandidate,
        ),
        (
            vec![root(None, "first", "*"), root(None, "second", "*")],
            CatalogErrorCode::ResolutionConflict,
        ),
        (Vec::new(), CatalogErrorCode::ResolutionRequestInvalid),
    ];
    for (roots, code) in cases {
        assert_eq!(
            f.resolve(&sources, &roots, &[]).unwrap_err().code(),
            code,
            "roots {roots:?}"
        );
    }
    let roots = [root(None, "app", "*")];
    let lock = f.resolve(&sources, &roots, &[]).unwrap();
    assert_eq!(
        lock.artifacts()[0].identity().version,
        Version::new(1, 0, 0)
    );
    let wrong_digest = pin("team-source", "team", "app", "1.0.0", 'd');
    assert_eq!(
        f.resolve(&sources, &roots, &[wrong_digest])
            .unwrap_err()
            .code(),
        CatalogErrorCode::IncompatibleCandidate,
    );
    let mut wrong_target = pin("team-source", "team", "app", "1.0.0", 'a');
    wrong_target.platform = platform("linux/aarch64");
    assert_eq!(
        f.resolve(&sources, &roots, &[wrong_target])
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionConflict,
    );
    assert_eq!(fs::read_dir(&f.state).unwrap().count(), 0);
}

#[trace("FR-085-AC-3")]
#[test]
fn resolution_limits_bound_both_graph_width_and_candidate_search() {
    let f = Fixture::new();
    let many_roots: Vec<_> = (0..129)
        .map(|index| root(Some("team"), &format!("root-{index}"), "*"))
        .collect();
    assert_eq!(
        f.resolve(&[], &many_roots, &[]).unwrap_err().code(),
        CatalogErrorCode::ResolutionLimit
    );
    let mut releases = vec![entry("z", "1.0.0", release(Vec::new()))];
    for number in 0..65 {
        let version = format!("1.0.{number}");
        releases.push(entry("a", &version, release(Vec::new())));
        releases.push(entry(
            "b",
            &version,
            release(vec![dependency("team", "z", "^2")]),
        ));
    }
    let catalog = f.catalog("team-source", "team", releases);
    let roots = [
        root(None, "a", "*"),
        root(None, "b", "*"),
        root(None, "z", "^1"),
    ];
    assert_eq!(
        f.resolve(&[catalog], &roots, &[]).unwrap_err().code(),
        CatalogErrorCode::ResolutionLimit,
    );
}

fn bundle_fixture(f: &Fixture) -> CatalogSource {
    let server = declaration(ContributionKind::Server, "web");
    let local = declaration(ContributionKind::Command, "prepare");
    let mut profile = declaration(ContributionKind::Profile, "deployment");
    profile
        .members
        .push(member(id("team", "service"), MemberKind::Server, "web"));
    let mut bundle = declaration(ContributionKind::Bundle, "full");
    bundle.members = vec![
        member(id("team", "app"), MemberKind::Command, "prepare"),
        member(id("team", "service"), MemberKind::Profile, "deployment"),
    ];
    f.catalog(
        "local",
        "team",
        vec![
            entry(
                "app",
                "1.0.0",
                CatalogRelease {
                    host: None,
                    contributions: vec![bundle, local],
                    ..release(Vec::new())
                },
            ),
            entry(
                "service",
                "2.0.0",
                CatalogRelease {
                    host: None,
                    contributions: vec![server.clone()],
                    ..release(Vec::new())
                },
            ),
            entry(
                "service",
                "1.0.0",
                CatalogRelease {
                    host: None,
                    contributions: vec![server, profile],
                    ..release(Vec::new())
                },
            ),
        ],
    )
}

#[trace("FR-085-AC-4")]
#[test]
fn bundle_members_bind_to_named_contributions_in_exact_artifacts() {
    let f = Fixture::new();
    let source = bundle_fixture(&f);
    let roots = [root(None, "app", "*")];
    let lock = f.resolve(from_ref(&source), &roots, &[]).unwrap();
    let app = &lock.artifacts()[0];
    let service = &lock.artifacts()[1];
    assert_eq!(app.dependencies(), &[id("team", "service")]);
    assert_eq!(service.dependencies(), []);
    assert_eq!(service.identity().version, Version::new(1, 0, 0));
    assert_eq!(
        app.contributions()[1].members[1].module,
        service.identity().module
    );
    assert_eq!(
        app.contributions()[1].members[1].name,
        service.contributions()[1].key.name.as_str()
    );

    let pin = pin("local", "team", "service", "2.0.0", 'a');
    assert_eq!(
        f.resolve(&[source], &roots, &[pin]).unwrap_err().code(),
        CatalogErrorCode::IncompatibleCandidate,
        "the pinned version has a server but the bundle requires its named profile",
    );
}

#[trace("FR-086-AC-1")]
#[test]
fn a_project_lock_load_is_read_only_and_bound_to_one_canonical_scope() {
    let f = Fixture::new();
    let project = f.directory("project");
    let second_project = f.directory("second-project");
    let alternate_root = f.directory("alternate-state");
    let first_scope = InstallScope::project(&f.state, &project).unwrap();
    let other_project = InstallScope::project(&f.state, &second_project).unwrap();
    let other_root = InstallScope::project(&alternate_root, &project).unwrap();
    assert_eq!(
        first_scope,
        InstallScope::project(&project.join("../state"), &f.state.join("../project/.")).unwrap(),
    );
    #[cfg(unix)]
    {
        let alias = f.temp.path().join("alias");
        std::os::unix::fs::symlink(&project, &alias).unwrap();
        assert_eq!(
            first_scope,
            InstallScope::project(&f.state, &alias).unwrap()
        );
    }
    let market = f.marketplace(&[bundle_fixture(&f)]);
    let roots = [root(None, "app", "*")];
    let request = ResolutionRequest {
        scope: &first_scope,
        platform: &f.platform,
        roots: &roots,
        pins: &[],
    };
    let project_lock = market
        .resolve(request, SearchMode::Refresh, 1)
        .unwrap()
        .into_lock();
    let project_bytes = project_lock.encode().unwrap();
    let lock_path = project.join("ix.lock");
    fs::write(&lock_path, &project_bytes).unwrap();
    assert_eq!(
        ResolutionLock::read_file(&lock_path, &first_scope).unwrap(),
        project_lock
    );
    for wrong_scope in [&f.scope, &other_project, &other_root] {
        assert_eq!(
            ResolutionLock::read_file(&lock_path, wrong_scope)
                .unwrap_err()
                .code(),
            CatalogErrorCode::ResolutionLockInvalid,
        );
    }
    for scope in [&f.scope, &other_project] {
        let lock = market
            .resolve(
                ResolutionRequest { scope, ..request },
                SearchMode::Offline,
                2,
            )
            .unwrap()
            .into_lock();
        let bytes = lock.encode().unwrap();
        assert_ne!(bytes, project_bytes);
        assert_eq!(ResolutionLock::decode(&bytes, scope).unwrap(), lock);
        assert_eq!(lock.scope(), *scope);
    }
    assert_eq!(fs::read(&lock_path).unwrap(), project_bytes);
    assert_eq!(fs::read_dir(&project).unwrap().count(), 1);
    for directory in [&f.state, &alternate_root, &second_project] {
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
    }
}

#[trace("FR-086-AC-2")]
#[test]
fn lock_decode_normalizes_order_and_refuses_invalid_graphs_and_wire_data() {
    let f = Fixture::new();
    let lock = f
        .resolve(&[bundle_fixture(&f)], &[root(None, "app", "*")], &[])
        .unwrap();
    let bytes = lock.encode().unwrap();
    let baseline: Value = serde_json::from_slice(&bytes).unwrap();
    let mut permuted = baseline.clone();
    permuted["artifacts"][0]["contributions"][1]["members"]
        .as_array_mut()
        .unwrap()
        .reverse();
    permuted["artifacts"][0]["contributions"]
        .as_array_mut()
        .unwrap()
        .reverse();
    permuted["artifacts"].as_array_mut().unwrap().reverse();
    let decoded =
        ResolutionLock::decode(&serde_json::to_vec(&permuted).unwrap(), &f.scope).unwrap();
    assert_eq!(decoded.encode().unwrap(), bytes);

    let invalid = [
        ("/schema_version", json!(2)),
        ("/scope/kind", json!("other")),
        ("/platform", json!("linux/aarch64")),
        ("/roots", json!([])),
        ("/roots", json!([id("team", "app"), id("team", "app")])),
        ("/roots/0", json!("team/../app")),
        ("/roots/0", json!("team/missing")),
        ("/artifacts/0/artifact/digest", json!("sha256:bad")),
        ("/artifacts/1/artifact/module", json!(id("team", "app"))),
        (
            "/artifacts/0/dependencies",
            json!([id("team", "service"), id("team", "service")]),
        ),
        ("/artifacts/0/dependencies", json!([id("team", "missing")])),
        ("/artifacts/1/dependencies", json!([id("team", "app")])),
        (
            "/artifacts/0/contributions/1/members/1/name",
            json!("missing"),
        ),
        ("/artifacts/0/dependencies", json!([])),
        ("/artifacts", json!([baseline["artifacts"][0].clone()])),
    ];
    for (pointer, replacement) in invalid {
        let mut malformed = baseline.clone();
        *malformed.pointer_mut(pointer).unwrap() = replacement;
        assert_eq!(
            ResolutionLock::decode(&serde_json::to_vec(&malformed).unwrap(), &f.scope)
                .unwrap_err()
                .code(),
            CatalogErrorCode::ResolutionLockInvalid,
            "invalid lock field {pointer}",
        );
    }
    let mut unreachable = baseline.clone();
    unreachable["roots"] = json!([id("team", "service")]);
    let mut unknown = baseline;
    unknown["scope"]["approved"] = json!(true);
    for malformed in [unknown, unreachable] {
        assert_eq!(
            ResolutionLock::decode(&serde_json::to_vec(&malformed).unwrap(), &f.scope)
                .unwrap_err()
                .code(),
            CatalogErrorCode::ResolutionLockInvalid,
        );
    }
    let oversized = vec![b' '; MAX_RESOLUTION_LOCK_BYTES + 1];
    assert_eq!(
        ResolutionLock::decode(&oversized, &f.scope)
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionLockTooLarge,
    );
}

#[trace("FR-187-AC-2")]
#[test]
fn an_approved_release_covers_only_its_exact_catalog_release() {
    let f = Fixture::new();
    let source = f.catalog(
        "catalog",
        "team",
        vec![
            entry("app", "1.0.0", release(Vec::new())),
            entry("other", "1.0.0", release(Vec::new())),
        ],
    );
    let lock = f
        .resolve(
            std::slice::from_ref(&source),
            &[root(None, "app", "*")],
            &[],
        )
        .unwrap();
    let approved = |value: &str| value.parse::<ApprovedRelease>().unwrap();
    assert!(approved("team/app@1.0.0").covers(&lock));
    for other in ["team/app@1.0.1", "team/other@1.0.0", "guild/app@1.0.0"] {
        assert!(!approved(other).covers(&lock), "{other}");
    }

    // A second root is more than the release that was approved.
    let two = f
        .resolve(
            &[source],
            &[root(None, "app", "*"), root(None, "other", "*")],
            &[],
        )
        .unwrap();
    assert!(!approved("team/app@1.0.0").covers(&two));

    // A directory can claim the same name and version.
    let mut linked: Value = serde_json::from_slice(&lock.encode().unwrap()).unwrap();
    linked["artifacts"][0]["artifact"]["source"] = json!("local-link");
    let linked = ResolutionLock::decode(&serde_json::to_vec(&linked).unwrap(), &f.scope).unwrap();
    assert!(!approved("team/app@1.0.0").covers(&linked));

    for malformed in [
        "",
        "team/app",
        "app@1.0.0",
        "team/app@",
        "team/app@*",
        "team/app@^1.0.0",
        "team/app@1.0",
        "team/../app@1.0.0",
        " team/app@1.0.0",
    ] {
        assert_eq!(
            malformed.parse::<ApprovedRelease>().unwrap_err().code(),
            CatalogErrorCode::SelectionInvalid,
            "{malformed:?}"
        );
    }
}

#[trace("FR-084-AC-2", "FR-085-AC-2", "FR-086-AC-2")]
#[test]
fn qualified_storage_namespace_is_checked_at_each_install_boundary() {
    let f = Fixture::new();
    let publisher = "abcdefghij";
    let boundary = "a".repeat(46);
    let overlong = "a".repeat(47);
    let legacy_name = "z".repeat(64);
    let exact = entry(&boundary, "1.0.0", release(Vec::new()));
    let legacy = CatalogEntry::new(
        module_name(&legacy_name),
        Version::new(1, 0, 0),
        vec![ContributionKind::Command],
    );
    let source = f.catalog("local", publisher, vec![legacy, exact]);
    let market = f.marketplace(from_ref(&source));
    let rows = market
        .search(SearchRequest {
            query: Some(&legacy_name),
            source: None,
            mode: SearchMode::Refresh,
            now: 1,
        })
        .unwrap()
        .rows;
    assert_eq!(rows[0].name, module_name(&legacy_name));

    let mut bundle = declaration(ContributionKind::Bundle, "all");
    bundle
        .members
        .push(member(id(publisher, &boundary), MemberKind::Command, "run"));
    let release_with = |dependencies, contributions| CatalogRelease {
        host: None,
        contributions,
        ..release(dependencies)
    };
    let command = || vec![declaration(ContributionKind::Command, "run")];
    for item in [
        entry(&boundary, "1.0.0", release_with(Vec::new(), command())),
        entry(
            "dep",
            "1.0.0",
            release_with(vec![dependency(publisher, &boundary, "*")], command()),
        ),
        entry("bundle", "1.0.0", release_with(Vec::new(), vec![bundle])),
    ] {
        let valid = json!({
            "schema_version": 1, "publisher": publisher, "entries": [item],
        })
        .to_string();
        assert!(CatalogIndex::decode(valid.as_bytes()).is_ok());
        let invalid = valid.replace(&boundary, &overlong);
        assert_ne!(invalid, valid);
        assert_eq!(
            CatalogIndex::decode(invalid.as_bytes()).unwrap_err().code(),
            CatalogErrorCode::IndexInvalid
        );
    }
    let oversized = entry(&overlong, "1.0.0", release(Vec::new()));
    assert_eq!(
        CatalogIndex::try_new(publisher_id(publisher), vec![oversized])
            .unwrap_err()
            .code(),
        CatalogErrorCode::IndexInvalid,
    );
    assert!(ModuleId::try_new(publisher, &overlong).is_err());

    for request in [
        root(Some(publisher), &overlong, "*"),
        root(None, &legacy_name, "*"),
    ] {
        assert_eq!(
            f.resolve(from_ref(&source), &[request], &[])
                .unwrap_err()
                .code(),
            CatalogErrorCode::ResolutionRequestInvalid,
        );
    }
    let roots = [root(Some(publisher), &boundary, "*")];
    let lock = f.resolve(from_ref(&source), &roots, &[]).unwrap();
    let bytes = lock.encode().unwrap();
    assert_eq!(ResolutionLock::decode(&bytes, &f.scope).unwrap(), lock);
    let candidate = str::from_utf8(&bytes)
        .unwrap()
        .replace(&boundary, &overlong);
    assert_eq!(
        ResolutionLock::decode(candidate.as_bytes(), &f.scope)
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionLockInvalid,
    );
}

#[trace("FR-085-AC-1")]
#[test]
fn equal_precedence_versions_have_total_build_metadata_order() {
    let f = Fixture::new();
    let builds = [
        "", "+0", "+00", "+1", "+1.alpha", "+01", "+2", "+10", "+alpha", "+alpha.1",
    ];
    let expected = builds.map(|suffix| format!("1.0.0{suffix}"));
    let entries: Vec<_> = expected
        .iter()
        .rev()
        .map(|version| entry("tool", version, release(Vec::new())))
        .collect();
    let index = CatalogIndex::try_new(publisher_id("team"), entries.clone()).unwrap();
    assert_eq!(
        index
            .entries()
            .iter()
            .map(|item| item.version().to_string())
            .collect::<Vec<_>>(),
        expected
    );
    let permutation = CatalogIndex::try_new(
        publisher_id("team"),
        entries.iter().rev().cloned().collect(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_vec(&index).unwrap(),
        serde_json::to_vec(&permutation).unwrap()
    );
    let source = f.catalog("local", "team", entries);
    let roots = [root(None, "tool", "*")];
    let lock = f.resolve(&[source], &roots, &[]).unwrap();
    assert_eq!(
        lock.artifacts()[0].identity().version,
        Version::new(1, 0, 0)
    );
}

#[trace("FR-085-AC-3")]
#[test]
fn established_cycles_do_not_consume_choices_for_independent_modules() {
    let f = Fixture::new();
    let mut releases = vec![
        entry(
            "app",
            "2.0.0",
            release(vec![dependency("team", "app", "*")]),
        ),
        entry("app", "1.0.0", release(Vec::new())),
    ];
    for number in 0..64 {
        let version = format!("1.0.{number}");
        for name in ["tool-one", "tool-two"] {
            releases.push(entry(name, &version, release(Vec::new())));
        }
    }
    let source = f.catalog("local", "team", releases);
    let roots = [
        root(None, "app", "*"),
        root(None, "tool-one", "*"),
        root(None, "tool-two", "*"),
    ];
    let lock = f.resolve(&[source], &roots, &[]).unwrap();
    let selected: Vec<_> = lock
        .artifacts()
        .iter()
        .map(|item| item.identity().version.clone())
        .collect();
    assert_eq!(
        selected,
        [
            Version::new(1, 0, 0),
            Version::new(1, 0, 63),
            Version::new(1, 0, 63)
        ]
    );
}

#[trace("FR-085-AC-4")]
#[test]
fn joint_contribution_conflicts_are_distinct_from_absent_members() {
    let f = Fixture::new();
    let first = declaration(ContributionKind::Server, "first");
    let second = declaration(ContributionKind::Server, "second");
    let absent = declaration(ContributionKind::Server, "absent");
    let bundle = |name, second: &ContributionDeclaration| {
        let mut bundle = declaration(ContributionKind::Bundle, name);
        bundle.members = [&first, second]
            .into_iter()
            .map(|item| {
                member(
                    id("team", "service"),
                    MemberKind::Server,
                    item.key.name.as_str(),
                )
            })
            .collect();
        CatalogRelease {
            host: None,
            contributions: vec![bundle],
            ..release(Vec::new())
        }
    };
    let source = f.catalog(
        "local",
        "team",
        vec![
            entry("both", "1.0.0", bundle("both", &second)),
            entry("missing", "1.0.0", bundle("missing", &absent)),
            entry(
                "service",
                "1.0.0",
                CatalogRelease {
                    host: None,
                    contributions: vec![first],
                    ..release(Vec::new())
                },
            ),
            entry(
                "service",
                "2.0.0",
                CatalogRelease {
                    host: None,
                    contributions: vec![second],
                    ..release(Vec::new())
                },
            ),
        ],
    );
    for (request, code) in [
        ("both", CatalogErrorCode::ResolutionConflict),
        ("missing", CatalogErrorCode::IncompatibleCandidate),
    ] {
        assert_eq!(
            f.resolve(from_ref(&source), &[root(None, request, "*")], &[])
                .unwrap_err()
                .code(),
            code,
        );
    }
}

#[trace("FR-085-AC-3", "FR-086-AC-2")]
#[test]
fn v1_lock_and_resolver_enforce_the_128_artifact_boundary() {
    let f = Fixture::new();
    let names: Vec<_> = (0..129).map(|number| format!("part-{number:03}")).collect();
    let source = f.catalog(
        "local",
        "team",
        names
            .iter()
            .map(|name| entry(name, "1.0.0", release(Vec::new())))
            .collect(),
    );
    let roots: Vec<_> = names
        .iter()
        .map(|name| root(Some("team"), name, "*"))
        .collect();
    let (allowed, extra) = roots.split_at(128);
    let lock = f.resolve(from_ref(&source), allowed, &[]).unwrap();
    assert_eq!(lock.roots().len(), 128);
    assert_eq!(lock.artifacts().len(), 128);
    let bytes = lock.encode().unwrap();
    assert_eq!(ResolutionLock::decode(&bytes, &f.scope).unwrap(), lock);
    assert_eq!(
        f.resolve(from_ref(&source), &roots, &[])
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionLimit,
    );

    let extra_lock = f.resolve(from_ref(&source), extra, &[]).unwrap();
    let mut oversized: Value = serde_json::from_slice(&bytes).unwrap();
    let extra: Value = serde_json::to_value(extra_lock).unwrap();
    oversized["roots"]
        .as_array_mut()
        .unwrap()
        .push(extra["roots"][0].clone());
    oversized["artifacts"]
        .as_array_mut()
        .unwrap()
        .push(extra["artifacts"][0].clone());
    assert_eq!(
        ResolutionLock::decode(&serde_json::to_vec(&oversized).unwrap(), &f.scope)
            .unwrap_err()
            .code(),
        CatalogErrorCode::ResolutionLockInvalid,
    );
}
