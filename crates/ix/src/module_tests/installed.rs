// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Dispatch from installed receipts and persisted operator authority.

use std::collections::BTreeSet;
use std::env::consts::{ARCH, OS};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ix_discovery::{
    Chart, ChartCache, ChartPin, ChartRepository, ChartSource, ChartTag, DeployableRole,
    DeploymentMetadata, DiscoveryError, DiscoveryErrorCode, DiscoveryMode, GhcrOrganization,
    Namespace,
};
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, CatalogArtifacts,
    ContributionBinding, GrantBinding, GrantId, InstalledModules, Installer, LocalArtifacts,
    ModuleHost, ModuleSecrets, Revocation, Uninterrupted, module_config_file,
};
use ix_marketplace::{
    ArtifactDigest, CatalogCache, CatalogSource, InstallScope, Marketplace, ResolutionLock,
    SearchMode, SearchRequest, TargetPlatform,
};

use super::*;
use package::Published;

const STATE: &str = "IX_INSTALLED_TEST_STATE";
const DEMO: &str = "agent-ix/demo-tools";
const DEMO_STORAGE: &str = "mod-8-agent-ix-demo-tools";
const EXTRA: &str = "agent-ix/extra";
const LOOKED_UP: &str = r#"{"name":"alpha","size":3}"#;

/// A module with one command root and routes in both execution modes.
fn module(id: &str, root: &str, version: &str) -> String {
    format!(
        r#"
        manifest_version = 1
        id = "{id}"
        version = "{version}"
        [compatibility]
        host = "^1.2"
        protocols = [1]
        [[commands]]
        root = "{root}"
        [[commands.routes]]
        path = ["inspect"]
        help = "Inspect"
        executable = {{ entrypoint = "bin/demo", mode = "structured" }}
        [[commands.routes.arguments]]
        name = "scenario"
        kind = "positional"
        help = "Scenario"
        [[commands.routes]]
        path = ["configured"]
        help = "Inspect with settings"
        executable = {{ entrypoint = "bin/demo", mode = "structured" }}
        requires_config = ["endpoint", "use-cache", "port", "timeout"]
        [[commands.routes.arguments]]
        name = "scenario"
        kind = "positional"
        help = "Scenario"
        [[commands.routes]]
        path = ["authenticated"]
        help = "Inspect with a secret"
        executable = {{ entrypoint = "bin/demo", mode = "structured" }}
        requires_secrets = ["service-token"]
        [[commands.routes.arguments]]
        name = "scenario"
        kind = "positional"
        help = "Scenario"
        [[commands.routes]]
        path = ["export"]
        help = "Export"
        executable = {{ entrypoint = "bin/demo", mode = "passthrough" }}
        [[config]]
        name = "endpoint"
        kind = "string"
        [[config]]
        name = "use-cache"
        kind = "boolean"
        [[config]]
        name = "port"
        kind = "integer"
        [[config]]
        name = "timeout"
        kind = "float"
        [[secrets]]
        name = "service-token"
        description = "Service credential"
        "#
    )
}

/// Synthetic presence records that count each question.
#[derive(Clone, Default)]
struct Secrets {
    stored: Rc<RefCell<BTreeSet<(InstallScopeKey, String)>>>,
    questions: Rc<Cell<usize>>,
}

type InstallScopeKey = Option<PathBuf>;

fn key(scope: &InstallScope) -> InstallScopeKey {
    scope.project_root().map(Path::to_owned)
}

impl ModuleSecrets for Secrets {
    fn contains(&self, scope: &InstallScope, id: &str) -> std::result::Result<bool, BrokerFailure> {
        self.questions.set(self.questions.get() + 1);
        Ok(self.stored.borrow().contains(&(key(scope), id.to_owned())))
    }
}

/// What an approved plan changes.
#[derive(Clone, Copy, PartialEq)]
enum Change {
    /// Record the trust decisions and publish nothing.
    TrustOnly,
    Install,
}

/// One IX state root with a local catalog of synthetic packages.
struct State {
    directory: PathBuf,
    user: InstallScope,
    secrets: Secrets,
    /// Removes the directory with the state that created it.
    owner: Option<TempDir>,
}

impl State {
    fn new() -> Result<Self> {
        let owner = tempfile::tempdir_in(workspace()?)?;
        fs::create_dir(owner.path().join("state"))?;
        let mut state = Self::open(owner.path())?;
        state.owner = Some(owner);
        Ok(state)
    }

    fn open(directory: &Path) -> Result<Self> {
        Ok(Self {
            directory: directory.to_owned(),
            user: InstallScope::user(&directory.join("state"))?,
            secrets: Secrets::default(),
            owner: None,
        })
    }

    fn project(&self, name: &str) -> Result<InstallScope> {
        let directory = self.directory.join(name);
        fs::create_dir(&directory)?;
        Ok(InstallScope::project(self.user.state_root(), &directory)?)
    }

    fn store(&self) -> AuthorityStore {
        AuthorityStore::new(&self.user)
    }

    fn admission() -> Result<CanonicalAdmission> {
        Ok(CanonicalAdmission::new(
            Version::new(1, 2, 3),
            TargetPlatform::try_new(&format!("{OS}/{ARCH}"))?,
            BTreeSet::new(),
        ))
    }

    /// Package a manifest with the module executable and release it.
    fn publish(&self, manifest: &str, dependencies: &[&str]) -> Result<Published> {
        package::publish(&self.directory, &fixture()?, manifest, dependencies)
    }

    fn with_installer<T>(
        &self,
        scope: &InstallScope,
        run: impl FnOnce(&Installer<'_, CanonicalAdmission>) -> Result<T>,
    ) -> Result<T> {
        let sources = [package::source(&self.directory)?];
        let (artifacts, store) = (LocalArtifacts::new(&sources), self.store());
        let (admission, reserved) = (Self::admission()?, routes::reserved_roots());
        run(&Installer::new(
            scope.clone(),
            &artifacts,
            &store,
            Some(&admission),
            &reserved,
            ArtifactLimits::default(),
        )?)
    }

    /// Trust and activate `package` in `scope`, and return the digest of the installed artifact.
    ///
    /// The default build links the unpacked package, because it installs nothing from a catalog.
    fn install(&self, scope: &InstallScope, package: &Published) -> Result<ArtifactDigest> {
        if cfg!(feature = "catalog-writer") {
            self.admit_closure(scope, &[package], Change::Install)?;
            return Ok(package.digest.clone());
        }
        self.admit_link(scope, package, Change::Install)
    }

    fn admit_link(
        &self,
        scope: &InstallScope,
        package: &Published,
        change: Change,
    ) -> Result<ArtifactDigest> {
        let source = linked_directory(package);
        if !source.exists() {
            package::unpack(package, &source)?;
        }
        self.with_installer(scope, |installer| {
            let link = installer.capture_link(&source, &Uninterrupted)?;
            let digest = link.digest().clone();
            let lock = Self::admission()?.link_lock(scope, &link, None)?;
            let plan = installer.plan(lock, true, Some(&link))?;
            let approval = plan.authorize(|_| true)?;
            self.store().trust_install(&plan, &approval)?;
            if change == Change::Install {
                installer.install(
                    &plan,
                    &approval,
                    Some(link),
                    ArtifactAccess::Offline,
                    &Uninterrupted,
                )?;
            }
            Ok(digest)
        })
    }

    /// Admit a catalog closure to `scope`, with the root module first.
    fn admit_closure(
        &self,
        scope: &InstallScope,
        packages: &[&Published],
        change: Change,
    ) -> Result {
        let lock = catalog_lock(scope, packages)?;
        self.with_installer(scope, |installer| {
            let plan = installer.plan(lock, true, None)?;
            let approval = plan.authorize(|_| true)?;
            self.store().trust_install(&plan, &approval)?;
            if change == Change::Install {
                installer.install(
                    &plan,
                    &approval,
                    None,
                    ArtifactAccess::Offline,
                    &Uninterrupted,
                )?;
            }
            Ok(())
        })
    }

    /// The active binding of one command root.
    fn binding(&self, scope: &InstallScope, root: &str) -> Result<ContributionBinding> {
        self.with_installer(scope, |installer| {
            installer
                .bindings()?
                .into_iter()
                .find(|binding| binding.contribution.name.as_str() == root)
                .ok_or_else(|| format!("{root} is not active").into())
        })
    }

    /// Grant the synthetic lookup to `demo inspect` in the user scope.
    fn grant(&self) -> Result<GrantId> {
        Ok(self.store().grant(self.lookup_grant()?)?)
    }

    fn lookup_grant(&self) -> Result<GrantBinding> {
        let binding = self.binding(&self.user, "demo")?;
        Ok(GrantBinding {
            project: None,
            module: binding.module,
            receipt: binding.receipt,
            activation: binding.activation,
            command: vec!["demo".to_owned(), "inspect".to_owned()],
            operation: lookup(1)?,
            audience: AUDIENCE.to_owned(),
            secret: Some("service-token".to_owned()),
        })
    }

    /// Compose the active modules as a new invocation does.
    fn host(&self, scopes: &[InstallScope]) -> Result<InstalledHost> {
        self.host_with(scopes, Box::new(self.secrets.clone()))
    }

    fn host_with(
        &self,
        scopes: &[InstallScope],
        secrets: Box<dyn ModuleSecrets>,
    ) -> Result<InstalledHost> {
        Ok(InstalledHost {
            modules: InstalledModules::compose(
                ModuleHost {
                    authority: self.store(),
                    admission: Self::admission()?,
                    reserved_roots: routes::reserved_roots(),
                    limits: ArtifactLimits::default(),
                    secrets,
                },
                scopes,
            ),
            catalog: Catalog {
                operation: lookup(1)?,
                credentials: Cell::new(0),
                release: None,
                finished: None,
            },
        })
    }

    fn user_host(&self) -> Result<InstalledHost> {
        self.host(std::slice::from_ref(&self.user))
    }

    fn scratch(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    /// The only retained copy of the module executable.
    fn retained_executable(&self) -> Result<PathBuf> {
        let content = self.user.state_root().join("module-lifecycle/v1/content");
        let mut objects = fs::read_dir(content)?;
        let object = objects.next().ok_or("no content was retained")??;
        assert!(objects.next().is_none());
        Ok(object.path().join("bin/demo"))
    }
}

/// The directory that the default build links for `package`.
fn linked_directory(package: &Published) -> PathBuf {
    package.file.with_extension("linked")
}

/// Remove everything that `package` was installed from.
fn remove_source(package: &Published) -> Result {
    fs::remove_file(&package.file)?;
    let linked = linked_directory(package);
    if linked.exists() {
        fs::remove_dir_all(linked)?;
    }
    Ok(())
}

/// The lock of a catalog closure, with the root module first.
fn catalog_lock(scope: &InstallScope, packages: &[&Published]) -> Result<ResolutionLock> {
    let root = packages
        .first()
        .and_then(|root| root.node.pointer("/artifact/module"))
        .ok_or("a root package is required")?;
    let document = json!({
        "schema_version": 1, "scope": scope, "platform": format!("{OS}/{ARCH}"),
        "roots": [root],
        "artifacts": packages.iter().map(|package| &package.node).collect::<Vec<_>>(),
    });
    Ok(ResolutionLock::decode(
        document.to_string().as_bytes(),
        scope,
    )?)
}

struct InstalledHost {
    modules: InstalledModules,
    catalog: Catalog,
}

impl Providers for InstalledHost {
    fn modules(&self) -> ModuleRegistry<'_> {
        let mut registry = ModuleRegistry::new(routes::reserved_roots());
        let registered = self.modules.register(&mut registry);
        assert!(registered.is_ok(), "{registered:?}");
        registry.register_operation(&self.catalog);
        registry
    }

    fn supervision(&self) -> io::Result<Supervision> {
        Ok(Supervision {
            interrupts: Interrupts::from_pending(Arc::default()),
            passthrough: ChildScope::Owned,
        })
    }
}

impl InstalledHost {
    fn run(&self, args: &[&str]) -> Finished {
        run_host(self, args.iter().map(OsString::from), |_| {})
    }

    /// Run a route that marks `file` when its process starts.
    fn mark(&self, path: &[&str], file: &Path) -> Finished {
        let scenario = scenario_with("pid", file);
        self.run(&[path, &[scenario.as_str()]].concat())
    }
}

/// Synthetic transport whose package is fetched once before the offline replay.
struct InstrumentSource {
    index: Vec<u8>,
    package: Vec<u8>,
}

impl ix_marketplace::CatalogFetcher for InstrumentSource {
    fn fetch(
        &self,
        _: &ix_marketplace::CatalogSource,
    ) -> std::result::Result<Vec<u8>, ix_marketplace::CatalogError> {
        Ok(self.index.clone())
    }
}

impl ix_marketplace::PackageFetcher for InstrumentSource {
    fn fetch_package(
        &self,
        _: &ix_marketplace::CatalogSource,
        _: &ix_marketplace::PackageLocation,
        _: usize,
    ) -> std::result::Result<Vec<u8>, ix_marketplace::CatalogError> {
        Ok(self.package.clone())
    }

    fn fetch_release_asset(
        &self,
        _: &ix_marketplace::PackageRelease,
        _: &ix_marketplace::PackageLocation,
        _: usize,
    ) -> std::result::Result<Vec<u8>, ix_marketplace::CatalogError> {
        Err(ix_marketplace::CatalogError::new(
            ix_marketplace::CatalogErrorCode::FetchFailed,
            "the index names no GitHub release",
        ))
    }
}

/// A private catalog that assigns the root `meter`, read once into the cache.
struct AssignedCatalog {
    state: State,
    demo: Published,
    sources: [CatalogSource; 1],
    cache: CatalogCache,
    reserved: BTreeSet<String>,
}

fn assigned_catalog() -> Result<AssignedCatalog> {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "meter", "1.0.0"), &[])?;
    let registered: CatalogSource = serde_json::from_value(json!({
        "id": "fixture", "publisher":"agent-ix",
        "location":{"kind":"private", "endpoint":"https://test.example.test/index.json"}
    }))?;
    let mut index: Value =
        serde_json::from_slice(&fs::read(state.directory.join("ix-index.json"))?)?;
    index.as_object_mut().ok_or("catalog index")?.insert(
        "assignments".to_owned(),
        json!([{"root":"meter","module":DEMO,"environment":["METER_HOME","METER_CACHE_*"]}]),
    );
    fs::write(state.directory.join("ix-index.json"), index.to_string())?;
    let transport = InstrumentSource {
        index: index.to_string().into_bytes(),
        package: fs::read(&demo.file)?,
    };
    let mut reserved = routes::reserved_roots();
    reserved.extend(crate::optional::reserved_routes().into_keys().flatten());
    let cache = CatalogCache::new(state.directory.join("offline-index")).with_assignment_policy(
        vec![ix_marketplace::HttpsEndpoint::try_new(
            "https://test.example.test/index.json",
        )?],
        reserved.clone(),
    );
    let sources = [registered.clone()];
    let market = Marketplace::try_new(sources.clone(), cache.clone(), transport)?;
    let report = market.search(SearchRequest {
        query: None,
        source: Some(registered.id()),
        mode: SearchMode::Refresh,
        now: 1,
    })?;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert!(
        report
            .rows
            .iter()
            .all(|entry| entry.party == ModuleOrigin::FirstParty)
    );
    Ok(AssignedCatalog {
        state,
        demo,
        sources,
        cache,
        reserved,
    })
}

#[test]
#[trace("FR-200-AC-4", "FR-202-AC-5")]
fn a_cached_assignment_names_its_absent_module_until_the_source_is_removed() -> Result {
    let AssignedCatalog {
        state,
        sources,
        cache,
        ..
    } = assigned_catalog()?;
    let mut inactive = state.user_host()?;
    inactive.modules = inactive
        .modules
        .with_assignments(cache.assignments(&sources)?);
    let unavailable = inactive.run(&["meter"]);
    assert!(
        unavailable.stderr.contains("provider_unavailable"),
        "{unavailable:?}"
    );
    assert!(unavailable.stderr.contains(DEMO), "{unavailable:?}");
    let mut removed = state.user_host()?;
    removed.modules = removed.modules.with_assignments(cache.assignments(&[])?);
    let absent = removed.run(&["meter"]);
    assert!(absent.stderr.contains("command_not_found"), "{absent:?}");
    assert!(!absent.stderr.contains(DEMO));
    assert!(!inactive.run(&["--help"]).stdout.contains(DEMO));
    Ok(())
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to approve and install an assigned module"
)]
#[trace("FR-200-AC-4", "FR-200-AC-7", "FR-201-AC-3", "FR-202-AC-5")]
#[expect(
    clippy::too_many_lines,
    reason = "one module goes from its assignment through approval to dispatch"
)]
fn an_assigned_module_needs_its_own_approval_and_dispatches_after_it() -> Result {
    let AssignedCatalog {
        state,
        demo,
        sources,
        cache,
        reserved,
    } = assigned_catalog()?;
    let adapter = State::admission()?;
    let store = state.store();
    let offline_fetcher = InstrumentSource {
        index: fs::read(state.directory.join("ix-index.json"))?,
        package: fs::read(&demo.file)?,
    };
    let catalog = CatalogArtifacts::new(
        &sources,
        &cache,
        &offline_fetcher,
        ArtifactLimits::default(),
        ArtifactAccess::Offline,
    );
    let installer = Installer::new(
        state.user.clone(),
        &catalog,
        &store,
        Some(&adapter),
        &reserved,
        ArtifactLimits::default(),
    )?;
    let lock = catalog_lock(&state.user, &[&demo])?;
    let plan = installer.plan(lock.clone(), true, None)?;
    let release = format!("{DEMO}@1.0.0").parse::<ix_marketplace::ApprovedRelease>()?;
    assert!(release.covers(&lock));
    assert_eq!(
        plan.party(
            lock.artifacts()
                .first()
                .ok_or("a locked artifact")?
                .identity()
        ),
        ModuleOrigin::FirstParty
    );
    let terminal = Terminal::piped();
    let mut diagnostics = Vec::new();
    {
        let mut session = terminal.diagnostic_session(
            &mut diagnostics,
            ix_cli_kit::streams::DiagnosticsFormat::default(),
        );
        let mut output = crate::dispatch::InvocationOutput {
            stdout: &mut Vec::new(),
            renderer: terminal.stdout,
            terminal: &mut session,
            command_failed: false,
        };
        assert!(
            crate::lifecycle::confirm_install(&mut output, &plan, &store, "", Some(&release))
                .is_err()
        );
    }
    let report = String::from_utf8(diagnostics)?;
    assert!(
        report.contains("METER_CACHE_*") && report.contains("METER_HOME"),
        "{report}"
    );
    assert!(
        report.contains("first-party") && report.contains("fixture"),
        "{report}"
    );
    assert!(!report.contains("module_install_preapproved"));
    assert!(installer.list()?.is_empty());
    let approval = plan.authorize(|_| true)?;
    store.trust_install(&plan, &approval)?;
    installer.install(
        &plan,
        &approval,
        None,
        ArtifactAccess::Online,
        &Uninterrupted,
    )?;
    let offline = installer.plan(lock, true, None)?;
    installer.install(
        &offline,
        &offline.authorize(|_| true)?,
        None,
        ArtifactAccess::Offline,
        &Uninterrupted,
    )?;
    let active = state.user_host()?;
    let registry = active.modules();
    let command = registry
        .command("meter")
        .map_err(|e| format!("{e:?}"))?
        .ok_or("meter not assigned")?;
    assert_eq!(command.origin(), ModuleOrigin::FirstParty);
    assert!(
        installer
            .list()?
            .iter()
            .all(|row| row.party == ModuleOrigin::FirstParty)
    );
    active
        .run(&["meter", "inspect", "ok"])
        .succeeded("{\"exact\": 1.50, \"large\": 12345678901234567890123}\n");
    Ok(())
}

/// Assert that `path` starts and leaves its mark.
fn assert_starts(host: &InstalledHost, path: &[&str], file: &Path) -> Result {
    host.mark(path, file).succeeded("{}\n");
    fs::remove_file(file)?;
    Ok(())
}

/// Assert that `path` is refused before a process starts.
fn assert_refused(host: &InstalledHost, path: &[&str], file: &Path, reason: BrokerFailure) {
    let kind = json!(reason);
    let finished = host.mark(path, file);
    let records = finished.records();
    let record = records.last().unwrap_or(&Value::Null);
    assert_eq!(record.get("kind"), Some(&kind), "{finished:?}");
    assert_ne!(finished.exit, ExitCode::SUCCESS);
    assert_eq!(finished.stdout, "");
    assert!(!file.exists(), "{path:?} started for {kind}");
}

#[trace("FR-131-AC-1")]
#[test]
fn installed_commands_run_in_both_modes_from_their_retained_artifact() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    state.install(&state.user, &demo)?;
    remove_source(&demo)?;
    let host = state.user_host()?;
    host.run(&["demo", "inspect", "ok"])
        .succeeded("{\"exact\": 1.50, \"large\": 12345678901234567890123}\n");
    let exported = host.run(&["demo", "export", "exit", "7"]);
    assert_eq!(exported.exit, ExitCode::from(7), "{exported:?}");
    Ok(())
}

#[trace("FR-131-AC-2")]
#[test]
fn project_modules_join_user_modules_only_in_their_project() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    let extra = state.publish(&module(EXTRA, "extra", "1.0.0"), &[])?;
    let project = state.project("project")?;
    let other = state.project("other")?;
    state.install(&state.user, &demo)?;
    state.install(&project, &extra)?;
    for (scopes, has_extra) in [
        (vec![state.user.clone(), project], true),
        (vec![state.user.clone(), other], false),
        (vec![state.user.clone()], false),
    ] {
        let host = state.host(&scopes)?;
        host.run(&["demo", "inspect", "partial"]);
        let file = state.scratch("pid");
        assert_starts(&host, &["demo", "inspect"], &file)?;
        if has_extra {
            assert_starts(&host, &["extra", "inspect"], &file)?;
        } else {
            host.run(&["extra", "inspect"]).failed(
                ix_cli_kit::exit::RESERVED_COMMAND_NOT_FOUND,
                "command_not_found",
                None,
            );
        }
        assert_eq!(host.run(&["--help"]).stdout.contains("extra"), has_extra);
    }
    Ok(())
}

#[trace("FR-131-AC-3", "FR-064-AC-3")]
#[test]
fn a_revoked_module_is_refused_and_the_others_stay_usable() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    let extra = state.publish(&module(EXTRA, "extra", "1.0.0"), &[])?;
    let installed = state.install(&state.user, &demo)?;
    state.install(&state.user, &extra)?;
    let file = state.scratch("pid");
    let selected = state.user_host()?;
    state.store().revoke(&Revocation::Artifact(installed))?;
    for host in [selected, state.user_host()?] {
        assert_refused(
            &host,
            &["demo", "inspect"],
            &file,
            BrokerFailure::TrustDenied,
        );
        assert_starts(&host, &["extra", "inspect"], &file)?;
    }
    let help = state.user_host()?.run(&["--help"]);
    assert_eq!(help.exit, ExitCode::SUCCESS);
    assert!(!help.stdout.contains(DEMO), "{help:?}");
    assert!(help.stdout.contains(EXTRA), "{help:?}");
    Ok(())
}

#[trace("FR-131-AC-3", "FR-064-AC-2")]
#[test]
fn damaged_retained_content_is_refused_before_and_after_selection() -> Result {
    use std::os::unix::fs::PermissionsExt;

    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    state.install(&state.user, &demo)?;
    let selected = state.user_host()?;
    let executable = state.retained_executable()?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    fs::OpenOptions::new()
        .append(true)
        .open(&executable)?
        .write_all(b"altered")?;
    let file = state.scratch("pid");
    for host in [selected, state.user_host()?] {
        assert_refused(
            &host,
            &["demo", "inspect"],
            &file,
            BrokerFailure::ArtifactMismatch,
        );
    }
    assert!(!state.user_host()?.run(&["--help"]).stdout.contains(DEMO));
    Ok(())
}

#[trace("FR-131-AC-3", "FR-064-AC-1", "FR-064-AC-5")]
#[test]
fn a_superseded_selection_starts_nothing() -> Result {
    let state = State::new()?;
    let first = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    state.install(&state.user, &first)?;
    let selected = state.user_host()?;
    let second = state.publish(&module(DEMO, "demo", "2.0.0"), &[])?;
    state.install(&state.user, &second)?;
    let file = state.scratch("pid");
    assert_refused(
        &selected,
        &["demo", "inspect"],
        &file,
        BrokerFailure::ActivationStale,
    );
    assert_starts(&state.user_host()?, &["demo", "inspect"], &file)
}

#[trace("FR-131-AC-4")]
#[test]
fn one_damaged_scope_refuses_the_commands_of_every_scope() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    let extra = state.publish(&module(EXTRA, "extra", "1.0.0"), &[])?;
    let project = state.project("project")?;
    state.install(&state.user, &demo)?;
    state.install(&project, &extra)?;
    let scopes = [state.user.clone(), project];
    let routes = [["demo", "inspect"], ["extra", "inspect"]];
    let file = state.scratch("pid");

    let lifecycle = state.user.state_root().join("module-lifecycle/v1");
    let mut records = vec![lifecycle.join("authority.json")];
    for scope in fs::read_dir(lifecycle.join("scopes"))? {
        records.push(scope?.path().join("current.json"));
    }
    assert_eq!(records.len(), 3);
    for record in records {
        let valid = fs::read(&record)?;
        fs::write(&record, "{}")?;
        let host = state.host(&scopes)?;
        for route in &routes {
            assert_refused(&host, route, &file, BrokerFailure::StateInvalid);
        }
        for builtin in [&["--help"][..], &["version"], &["completion", "bash"]] {
            let finished = host.run(builtin);
            assert_eq!(finished.exit, ExitCode::SUCCESS, "{finished:?}");
            assert!(!finished.stdout.contains(DEMO), "{finished:?}");
        }
        fs::write(&record, valid)?;
        let host = state.host(&scopes)?;
        for route in &routes {
            assert_starts(&host, route, &file)?;
        }
    }
    Ok(())
}

#[trace("FR-132-AC-3", "FR-132-AC-4")]
#[test]
fn a_linked_or_unreadable_configuration_file_starts_nothing() -> Result {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    state.install(&state.user, &demo)?;
    let host = state.user_host()?;
    let file = state.scratch("pid");
    let route = &["demo", "configured"];
    let path = module_config_file(&state.user, DEMO_STORAGE);
    fs::create_dir_all(path.parent().ok_or("the file has no directory")?)?;
    let valid = json!({
        "endpoint": "https://service.example", "use-cache": false, "port": 8080, "timeout": 1.5,
    });
    let target = state.scratch("settings.json");
    fs::write(&target, valid.to_string())?;

    for linked in [target.as_path(), Path::new("absent")] {
        symlink(linked, &path)?;
        assert_refused(&host, route, &file, BrokerFailure::StateInvalid);
        assert_starts(&host, &["demo", "inspect"], &file)?;
        fs::remove_file(&path)?;
    }
    fs::copy(&target, &path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
    assert_refused(&host, route, &file, BrokerFailure::StorageUnavailable);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    assert_starts(&host, route, &file)
}

#[trace("FR-132-AC-1", "FR-132-AC-3")]
#[test]
fn required_configuration_must_match_every_declared_kind() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    let project = state.project("project")?;
    state.install(&project, &demo)?;
    let host = state.host(std::slice::from_ref(&project))?;
    let file = state.scratch("pid");
    let route = &["demo", "configured"];
    let denied = BrokerFailure::CapabilityDenied;
    assert_refused(&host, route, &file, denied);

    let path = module_config_file(&project, DEMO_STORAGE);
    assert_eq!(
        path.strip_prefix(&state.directory)?,
        Path::new("project/.ix/modules/mod-8-agent-ix-demo-tools.json")
    );
    fs::create_dir_all(path.parent().ok_or("the file has no directory")?)?;
    let valid = json!({
        "endpoint": "https://service.example", "use-cache": false, "port": 8080, "timeout": 1.5,
    });
    let altered = |name: &str, value: Option<Value>| -> Result<String> {
        let mut document = valid.clone();
        let members = document.as_object_mut().ok_or("not an object")?;
        members.remove(name);
        if let Some(value) = value {
            members.insert(name.to_owned(), value);
        }
        Ok(document.to_string())
    };
    for document in [
        valid.to_string(),
        altered("timeout", Some(json!(2)))?,
        altered("unrelated", Some(json!(null)))?,
    ] {
        fs::write(&path, document)?;
        assert_starts(&host, route, &file)?;
    }
    for document in [
        altered("endpoint", None)?,
        altered("endpoint", Some(json!(1)))?,
        altered("use-cache", Some(json!("true")))?,
        altered("port", Some(json!(1.5)))?,
        altered("timeout", Some(json!(null)))?,
    ] {
        fs::write(&path, &document)?;
        assert_refused(&host, route, &file, denied);
    }

    for document in ["{".to_owned(), "[]".to_owned(), " ".repeat(1024 * 1024 + 1)] {
        fs::write(&path, document)?;
        assert_refused(&host, route, &file, BrokerFailure::StateInvalid);
        assert_starts(&host, &["demo", "inspect"], &file)?;
    }
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    assert_refused(&host, route, &file, BrokerFailure::StateInvalid);
    assert_eq!(state.secrets.questions.get(), 0);
    Ok(())
}

#[trace("FR-132-AC-2", "FR-132-AC-3")]
#[test]
fn required_secrets_must_exist_in_the_scope_of_the_receipt() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    let project = state.project("project")?;
    state.install(&project, &demo)?;
    let host = state.host(std::slice::from_ref(&project))?;
    let file = state.scratch("pid");
    let route = &["demo", "authenticated"];
    let id = format!("{DEMO_STORAGE}.service-token");
    let stored = &state.secrets.stored;
    let denied = BrokerFailure::CapabilityDenied;
    assert_refused(&host, route, &file, denied);
    for other in [
        (None, id.clone()),
        (key(&project), "service-token".to_owned()),
    ] {
        stored.borrow_mut().insert(other);
        assert_refused(&host, route, &file, denied);
    }
    stored.borrow_mut().insert((key(&project), id));
    assert_starts(&host, route, &file)?;
    let questions = state.secrets.questions.get();
    assert_eq!(questions, 4);
    assert_starts(&host, &["demo", "inspect"], &file)?;
    assert_eq!(state.secrets.questions.get(), questions);
    Ok(())
}

#[cfg(target_os = "linux")]
#[trace("FR-132-AC-2", "FR-182-AC-3", "FR-182-AC-4")]
#[test]
fn a_stored_module_secret_admits_the_route_of_its_scope_only() -> Result {
    use std::os::unix::fs::PermissionsExt;

    use ix_secrets::{
        AgeStores, BackendMode, Declaration, LegacyId, ModuleAddress, SecretValue, Session,
        SystemKeyring, admitted_root,
    };

    use crate::secrets::module::{ScopedModuleSecrets, require_declared};

    // The build directory can be on a filesystem that age refuses.
    let owner = tempfile::tempdir()?;
    let user = owner.path().join("state");
    fs::create_dir(&user)?;
    fs::set_permissions(&user, fs::Permissions::from_mode(0o700))?;
    let config = user.join("config.yaml");
    fs::write(&config, "secretsBackend: age-file\n")?;
    // A file with wider access contributes no value, which would select the real keyring.
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
    let state = State::open(owner.path())?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    let project = state.project("project")?;
    state.install(&project, &demo)?;

    let roots = crate::config::resolve_roots(Some(user.as_os_str()), true)?;
    let selector = Some(OsString::from("isolated"));
    let secrets = ScopedModuleSecrets::new(roots, SystemKeyring, selector.clone());
    let host = state.host_with(std::slice::from_ref(&project), Box::new(secrets))?;
    let file = state.scratch("pid");
    let route = &["demo", "authenticated"];
    let id = LegacyId::try_new(&format!("{DEMO_STORAGE}.service-token"))?;
    let store = |scope: &InstallScope| -> Result {
        let root = admitted_root(scope.state_root());
        let address = ModuleAddress::for_scope(&root, scope.project_root(), &id)?;
        let session = Session::new(
            BackendMode::AgeFile,
            SystemKeyring,
            AgeStores::new(root, selector.clone()),
            |_: &str| None,
        );
        session.set(
            &Declaration::module(address),
            &SecretValue::new("synthetic-module-value"),
            &|| false,
        )?;
        Ok(())
    };
    let denied = BrokerFailure::CapabilityDenied;
    assert_refused(&host, route, &file, denied);
    store(&state.user)?;
    assert_refused(&host, route, &file, denied);
    store(&project)?;
    assert_starts(&host, route, &file)?;

    require_declared(&host.modules, &project, &id)?;
    assert!(require_declared(&host.modules, &state.user, &id).is_err());
    let other = LegacyId::try_new(&format!("{DEMO_STORAGE}.other-token"))?;
    assert!(require_declared(&host.modules, &project, &other).is_err());
    Ok(())
}

#[trace("FR-064-AC-6", "FR-130-AC-3")]
#[test]
fn a_grant_revoked_during_an_operation_denies_the_next_request() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    state.install(&state.user, &demo)?;
    let ungranted = state.user_host()?;
    ungranted
        .run(&["demo", "inspect", "broker"])
        .succeeded("[\"capability_denied\",\"capability_denied\"]\n");
    assert_eq!(ungranted.catalog.credentials.get(), 0);

    let selection = Revocation::Grant(state.grant()?);
    let mut host = state.user_host()?;
    host.run(&["demo", "inspect", "broker"])
        .succeeded(&format!("[{LOOKED_UP},{LOOKED_UP}]\n"));
    assert_eq!(host.catalog.credentials.replace(0), 2);

    let store = state.store();
    host.catalog.finished = Some(Arc::new(move || {
        assert!(
            store
                .revoke(&selection)
                .is_ok_and(|removed| !removed.is_empty())
        );
    }));
    host.run(&["demo", "inspect", "broker"])
        .succeeded(&format!("[{LOOKED_UP},\"capability_denied\"]\n"));
    assert_eq!(host.catalog.credentials.get(), 1);
    host.catalog.finished = None;
    assert_starts(&host, &["demo", "inspect"], &state.scratch("pid"))
}

#[trace("FR-064-AC-4", "FR-130-AC-2")]
#[test]
fn revoked_trust_stays_revoked_until_a_new_activation_and_grant() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    check_revoked_trust(&state, &["demo"], |change| {
        state.admit_link(&state.user, &demo, change)
    })
}

#[trace("FR-064-AC-4", "FR-130-AC-2")]
#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer, because only a catalog closure has a dependency"
)]
fn revoked_trust_of_a_dependency_refuses_the_module_that_needs_it() -> Result {
    let state = State::new()?;
    let demo = state.publish(&module(DEMO, "demo", "1.0.0"), &[])?;
    let extra = state.publish(&module(EXTRA, "extra", "1.0.0"), &[DEMO])?;
    check_revoked_trust(&state, &["demo", "extra"], |change| {
        state.admit_closure(&state.user, &[&extra, &demo], change)?;
        Ok(demo.digest.clone())
    })
}

/// Revoke `demo` while it runs, and require every command in `roots` to stay refused.
///
/// `admit` applies the same approved plan again and returns the digest of `demo`.
fn check_revoked_trust(
    state: &State,
    roots: &[&str],
    admit: impl Fn(Change) -> Result<ArtifactDigest>,
) -> Result {
    let installed = admit(Change::Install)?;
    let old_grant = state.lookup_grant()?;
    state.store().grant(old_grant.clone())?;

    // The child is running when the operator withdraws trust in its artifact.
    let mut host = state.user_host()?;
    let (store, selection) = (state.store(), Revocation::Artifact(installed));
    host.catalog.finished = Some(Arc::new(move || {
        assert!(
            store
                .revoke(&selection)
                .is_ok_and(|removed| !removed.is_empty())
        );
    }));
    host.run(&["demo", "inspect", "broker"])
        .succeeded(&format!("[{LOOKED_UP},\"trust_denied\"]\n"));
    assert_eq!(host.catalog.credentials.get(), 1);

    let refused = || -> Result {
        for root in roots {
            let reopened = reopen(state, &[root, "inspect", "broker"])?;
            assert_eq!(reopened.stdout, "", "{reopened:?}");
            assert_eq!(reopened.kind.as_deref(), Some("trust_denied"));
            assert_eq!(reopened.credentials, 0);
        }
        Ok(())
    };
    refused()?;

    // Trust alone does not restore the activation that used the old decision.
    admit(Change::TrustOnly)?;
    refused()?;

    admit(Change::Install)?;
    let renewed = state.lookup_grant()?;
    assert_ne!(renewed.activation, old_grant.activation);
    let denied = reopen(state, &["demo", "inspect", "broker"])?;
    assert_eq!(
        denied.stdout,
        "[\"capability_denied\",\"capability_denied\"]\n"
    );
    assert_eq!(denied.credentials, 0);
    state.store().grant(renewed)?;
    let granted = reopen(state, &["demo", "inspect", "broker"])?;
    assert_eq!(granted.stdout, format!("[{LOOKED_UP},{LOOKED_UP}]\n"));
    assert_eq!(granted.credentials, 2);
    Ok(())
}

/// Outcome of one invocation in a new process.
#[derive(Debug, serde::Serialize, Deserialize)]
struct Reopened {
    stdout: String,
    kind: Option<String>,
    credentials: usize,
}

/// Run one invocation against the persisted state in a new process.
fn reopen(state: &State, args: &[&str]) -> Result<Reopened> {
    let report = state.scratch("report.json");
    let child = Command::new(std::env::current_exe()?)
        .args(["--exact", "module_tests::installed::reopened_host"])
        .arg("--ignored")
        .env(STATE, &state.directory)
        .env(DRIVER_ARGS, serde_json::to_string(args)?)
        .output()?;
    assert!(child.status.success(), "{child:?}");
    let reopened = serde_json::from_slice(&fs::read(&report)?)?;
    fs::remove_file(report)?;
    Ok(reopened)
}

#[test]
#[ignore = "started by the tests that reopen persisted state"]
fn reopened_host() -> Result {
    let directory = std::env::var_os(STATE).ok_or("no state was selected")?;
    let args: Vec<String> = serde_json::from_str(&std::env::var(DRIVER_ARGS)?)?;
    let state = State::open(Path::new(&directory))?;
    let host = state.user_host()?;
    let finished = host.run(&args.iter().map(String::as_str).collect::<Vec<_>>());
    let records = finished.records();
    let report = Reopened {
        kind: records
            .last()
            .and_then(|record| text(record, "kind"))
            .map(str::to_owned),
        stdout: finished.stdout,
        credentials: host.catalog.credentials.get(),
    };
    fs::write(state.scratch("report.json"), serde_json::to_vec(&report)?)?;
    Ok(())
}

/// Registry with one synthetic chart.
struct OneChart;

impl ChartSource for OneChart {
    fn discover(
        &self,
        organization: &GhcrOrganization,
    ) -> std::result::Result<Vec<Chart>, DiscoveryError> {
        let invalid = |_| DiscoveryError::new(DiscoveryErrorCode::FetchFailed, "invalid fixture");
        Ok(vec![Chart {
            pin: ChartPin {
                organization: organization.clone(),
                repository: ChartRepository::try_new("charts/alpha")?,
                version: ChartTag::try_new("1.0.0")?,
                digest: ArtifactDigest::try_new(&format!("sha256:{}", "a".repeat(64)))
                    .map_err(invalid)?,
            },
            metadata: DeploymentMetadata {
                role: DeployableRole::Service,
                namespace: Namespace::try_new("apps")?,
                title: None,
                category: None,
                tags: Vec::new(),
                source: None,
                entry: None,
            },
        }])
    }
}

#[trace("FR-163-AC-1", "FR-163-AC-2")]
#[test]
fn a_granted_module_reaches_the_local_operations_of_the_base_distribution() -> Result {
    let state = State::new()?;
    let manifest = module(DEMO, "demo", "1.0.0").replace("^1.2", "*");
    let demo = state.publish(&manifest, &[])?;
    state.install(&state.user, &demo)?;
    let root = state.user.state_root().as_os_str().to_owned();
    let options = ["--no-project-config".into(), "--config-root".into(), root];
    let request = |operation: &str| {
        let scenario = format!("broker-request={operation}");
        let args = options
            .iter()
            .cloned()
            .chain(["demo", "inspect", &scenario].map(OsString::from))
            .collect::<Vec<_>>();
        let complete = [&["ix".into()], &args[..]].concat();
        let base = crate::dispatch::BaseDistribution::new(&complete);
        run_host(&base, args.iter().cloned(), |_| {})
    };
    request("ix.local.list").succeeded("\"capability_denied\"\n");
    for operation in ["ix.local.list", "ix.local.up", "ix.local.halt"] {
        state.store().grant(GrantBinding {
            operation: Operation {
                name: OperationName::try_new(operation)?,
                version: 1.try_into()?,
            },
            audience: "ix-local".to_owned(),
            secret: None,
            ..state.lookup_grant()?
        })?;
    }
    // The recorded catalog answers, so this test needs no registry.
    let roots = crate::config::resolve_roots(options.last().map(OsString::as_os_str), true)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    ChartCache::new(roots.cache().join("deployments/metadata")).load(
        &OneChart,
        &GhcrOrganization::try_new("agent-ix")?,
        DiscoveryMode::Refresh,
        now,
    )?;
    request("ix.local.list").succeeded(
        "{\"deployables\":[{\"name\":\"alpha\",\"namespace\":\"apps\",\"role\":\"service\",\"version\":\"1.0.0\"}]}\n",
    );
    for operation in ["ix.local.up", "ix.local.halt"] {
        request(operation).succeeded("\"invalid_parameters\"\n");
    }
    Ok(())
}
