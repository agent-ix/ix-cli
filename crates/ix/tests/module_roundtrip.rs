// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Author, publish, install and run synthetic modules through a local marketplace.
//!
//! The installer writes executables that this process then starts. Each build runs
//! one test of this file, so no other thread can fork while an executable is open for writing.

#![cfg(unix)]
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "the test asserts on synthetic documents"
)]

mod authoring;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ix_marketplace::execution::{
    ChildScope, Interrupts, ModuleRegistry, OperationGrant, RetainedArtifact, RouteAuthority,
    StructuredOutcome, Supervision, child_environment,
};
#[cfg(not(feature = "catalog-writer"))]
use ix_marketplace::lifecycle::CanonicalAdmission;
use ix_marketplace::lifecycle::{
    Admission, AdmissionContext, Admitted, ArtifactAccess, ArtifactLimits, ArtifactPin,
    ArtifactRequest, Authority, AuthorityRead, ContributionBinding, Installer, LifecycleCode,
    LifecycleError, LocalArtifacts, RegisteredApproval, TrustId, Uninterrupted,
};
use ix_marketplace::{
    ArtifactIdentity, CatalogCache, CatalogSource, CatalogSources, ContributionKind, InstallScope,
    Marketplace, ModuleName, ModuleOrigin, ModuleRequest, NativeFetcher, ResolutionLock,
    ResolutionRequest, SearchMode, TargetPlatform, manifest_contributions,
};
use ix_module::manifest::{self, AdmittedModule, CommandRoute, ModuleManifest, admit_artifact};
use ix_module::protocol::{BrokerFailure, Operation, PROTOCOL_VERSION, TerminalReport};
use ix_trace_rs::trace;
use semver::Version;

use authoring::{CASES, Workspace, result, success, tree};

fn running_platform() -> String {
    format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn admitted(
    id: &str,
    content: &Path,
) -> Result<AdmittedModule, ix_module::manifest::ManifestError> {
    admit_artifact(&manifest::AdmissionContext {
        host_version: &Version::parse(env!("CARGO_PKG_VERSION")).expect("host version"),
        platform: &running_platform(),
        protocols: &[PROTOCOL_VERSION],
        artifact_root: content,
        verified_id: &id.parse()?,
        reserved_roots: &BTreeSet::new(),
        reserved_routes: &BTreeMap::new(),
        root_owners: &BTreeMap::new(),
        storage_owners: &BTreeMap::new(),
        reserved_storage: &BTreeSet::new(),
    })
}

/// Admits a sealed package by the public contract alone.
struct ContractAdmission;

impl Admission for ContractAdmission {
    type Manifest = ModuleManifest;

    fn admit(
        &self,
        _context: AdmissionContext<'_>,
        identity: &ArtifactIdentity,
        sealed: &Path,
    ) -> Result<Admitted<ModuleManifest>, LifecycleError> {
        let rejected = || {
            LifecycleError::new(
                LifecycleCode::AdmissionRejected,
                "The synthetic candidate was refused.",
            )
        };
        let module = admitted(&identity.module.to_string(), sealed).map_err(|_| rejected())?;
        let manifest = module.manifest().clone();
        Ok(Admitted {
            contributions: manifest_contributions(&manifest).map_err(|_| rejected())?,
            manifest,
        })
    }
}

struct Trust;

impl Authority for Trust {
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>, LifecycleError> {
        Ok(Box::new(Self))
    }
}

impl AuthorityRead for Trust {
    fn registered_authorization(
        &self,
        _request: ArtifactRequest<'_>,
        _approval: &RegisteredApproval,
    ) -> Result<TrustId, LifecycleError> {
        Ok(TrustId(1))
    }

    fn authorization(&self, _request: ArtifactRequest<'_>) -> Result<TrustId, LifecycleError> {
        Ok(TrustId(1))
    }

    fn grant(
        &self,
        _binding: &ContributionBinding,
        _command: &[String],
        _operation: &Operation,
    ) -> Result<OperationGrant, LifecycleError> {
        Err(LifecycleError::new(
            LifecycleCode::CapabilityDenied,
            "The synthetic operator granted no operation.",
        ))
    }
}

struct Pinned(#[expect(dead_code, reason = "held until the child exits")] ArtifactPin);

impl RetainedArtifact for Pinned {}

/// Starts an installed route under the installer's lease and denies operations.
struct Installed<'a> {
    installer: &'a Installer<'a, ContractAdmission>,
    binding: ContributionBinding,
}

impl RouteAuthority for Installed<'_> {
    fn origin(&self) -> ModuleOrigin {
        ModuleOrigin::Community
    }

    fn launch(
        &self,
        _route: &CommandRoute,
        start: &mut dyn FnMut(&Path),
    ) -> Result<Box<dyn RetainedArtifact>, BrokerFailure> {
        let denied = |_| BrokerFailure::TrustDenied;
        let lease = self.installer.authorize(&self.binding).map_err(denied)?;
        let ((), pin) = lease
            .start(|pin| {
                start(pin.content());
                Ok(())
            })
            .map_err(denied)?;
        Ok(Box::new(Pinned(pin)))
    }

    fn operate(
        &self,
        _command_path: &[String],
        _operation: &Operation,
        _start: &mut dyn FnMut(&OperationGrant),
    ) -> Result<(), BrokerFailure> {
        Err(BrokerFailure::CapabilityDenied)
    }
}

/// One local marketplace and one empty installation scope.
struct Consumer {
    sources: Vec<CatalogSource>,
    cache: PathBuf,
    state: PathBuf,
}

impl Consumer {
    fn new(workspace: &Workspace, state: &str) -> Self {
        let state = workspace.path(state);
        fs::create_dir(&state).expect("state root");
        Self {
            sources: CatalogSources::new(workspace.path("root/marketplace"))
                .list()
                .expect("registered sources"),
            cache: state.with_extension("cache"),
            state,
        }
    }

    fn scope(&self) -> InstallScope {
        InstallScope::user(&self.state).expect("user scope")
    }

    fn resolve(&self, names: &[&str]) -> ResolutionLock {
        let roots: Vec<_> = names
            .iter()
            .map(|name| ModuleRequest {
                name: ModuleName::try_new(name).expect("module name"),
                publisher: None,
                version: "*".parse().expect("version range"),
                source: None,
            })
            .collect();
        Marketplace::try_new(
            self.sources.clone(),
            CatalogCache::new(self.cache.clone()),
            NativeFetcher::new(),
        )
        .expect("marketplace")
        .resolve(
            ResolutionRequest {
                scope: &self.scope(),
                platform: &TargetPlatform::try_new(&running_platform()).expect("platform"),
                roots: &roots,
                pins: &[],
            },
            SearchMode::Refresh,
            1,
        )
        .expect("resolution")
        .into_lock()
    }

    fn with_installer<T>(&self, run: impl FnOnce(&Installer<'_, ContractAdmission>) -> T) -> T {
        let artifacts = LocalArtifacts::new(&self.sources);
        let reservations: BTreeSet<String> = BTreeSet::new();
        let installer = Installer::new(
            self.scope(),
            &artifacts,
            &Trust,
            Some(&ContractAdmission),
            &reservations,
            ArtifactLimits::default(),
        )
        .expect("installer");
        run(&installer)
    }

    /// Installs `lock` offline, then passes the installer to `inspect`.
    fn install<T>(
        &self,
        lock: ResolutionLock,
        inspect: impl FnOnce(&Installer<'_, ContractAdmission>, Result<(), LifecycleError>) -> T,
    ) -> T {
        self.with_installer(|installer| {
            let plan = installer.plan(lock, true, None).expect("plan");
            let approval = plan.authorize(|_| true).expect("approval");
            let outcome = installer
                .install(
                    &plan,
                    &approval,
                    None,
                    ArtifactAccess::Offline,
                    &Uninterrupted,
                )
                .map(|_| ());
            inspect(installer, outcome)
        })
    }

    /// Links the directory of an author.
    #[cfg(not(feature = "catalog-writer"))]
    fn link(&self, directory: &Path) {
        let admission = CanonicalAdmission::new(
            Version::parse(env!("CARGO_PKG_VERSION")).expect("host version"),
            TargetPlatform::try_new(&running_platform()).expect("platform"),
            BTreeSet::new(),
        );
        self.with_installer(|installer| {
            let link = installer
                .capture_link(directory, &Uninterrupted)
                .expect("captured directory");
            let lock = admission
                .link_lock(&self.scope(), &link, None)
                .expect("link lock");
            let plan = installer.plan(lock, true, Some(&link)).expect("plan");
            let approval = plan.authorize(|_| true).expect("approval");
            installer
                .install(
                    &plan,
                    &approval,
                    Some(link),
                    ArtifactAccess::Offline,
                    &Uninterrupted,
                )
                .expect("link");
        });
    }

    fn refused(&self, lock: ResolutionLock, code: LifecycleCode) {
        self.install(lock, |installer, installed| {
            assert_eq!(installed.map_err(|error| error.code()), Err(code));
            assert!(installer.list().expect("listing").is_empty());
        });
    }
}

/// Runs the installed structured route and returns its payload.
fn ask(installer: &Installer<'_, ContractAdmission>) -> String {
    let binding = installer
        .bindings()
        .expect("bindings")
        .into_iter()
        .find(|binding| binding.contribution.kind == ContributionKind::Command)
        .expect("command binding");
    let (content, _pin) = installer
        .authorize(&binding)
        .and_then(|lease| lease.start(|pin| Ok(pin.content().to_owned())))
        .expect("installed content");
    let module = admitted("acme/demo", &content).expect("installed module");
    let authority = Installed { installer, binding };
    let mut registry = ModuleRegistry::new(BTreeSet::new());
    registry
        .register(&module, "demo", &authority)
        .expect("registration");
    let path = [OsStr::new("ask")];
    let (route, _) = registry
        .command("demo")
        .expect("eligible command")
        .and_then(|command| command.select(&path))
        .expect("declared route");
    let supervision = Supervision {
        interrupts: Interrupts::from_pending(Arc::default()),
        passthrough: ChildScope::Owned,
    };
    let outcome = route
        .run_structured(
            &registry,
            vec!["ok".to_owned()],
            child_environment(std::env::vars_os(), None, &[]),
            &supervision,
            &mut |_| {},
        )
        .expect("structured exchange");
    match outcome {
        StructuredOutcome::Report(TerminalReport::Ok { payload }) => payload.as_str().to_owned(),
        other => panic!("unexpected outcome {other:?}"),
    }
}

/// The author's directory and the package of each module.
type Authored = BTreeMap<&'static str, (PathBuf, PathBuf)>;

/// Validates, tests and packages both modules, and finds them in a local marketplace.
fn publish(workspace: &Workspace) -> Authored {
    let mut authored = BTreeMap::new();
    for (name, module) in [
        ("demo", workspace.executable("demo", CASES)),
        ("api", workspace.declarative("api")),
    ] {
        success(&workspace.module("validate", &module, &[]));
        success(&workspace.module("test", &module, &[]));
        let report = result(&workspace.package(&module, &[]));
        let package = report["package"].as_str().expect("package path");
        authored.insert(name, (module, PathBuf::from(package)));
    }
    let index = workspace.path("out/ix-index.json");
    let location = index.canonicalize().expect("index path");
    success(&workspace.ix([
        "marketplace",
        "add",
        "local",
        "--kind",
        "local",
        "--location",
        location.to_str().expect("UTF-8 workspace"),
        "--publisher",
        "acme",
    ]));
    for name in ["demo", "api"] {
        let rows = result(&workspace.ix(["search", name, "--json"]));
        assert_eq!(rows.as_array().map(Vec::len), Some(1), "{rows}");
        assert_eq!(rows[0]["name"], name);
    }
    authored
}

/// Requires that both modules are active and that the executable answers.
fn assert_active(installer: &Installer<'_, ContractAdmission>) {
    let active: Vec<_> = installer
        .list()
        .expect("listing")
        .iter()
        .map(|row| (row.artifact.module.to_string(), row.activation.is_some()))
        .collect();
    assert_eq!(active.len(), 2, "{active:?}");
    assert!(active.contains(&("acme/demo".to_owned(), true)));
    assert!(active.contains(&("acme/api".to_owned(), true)));
    let kinds: BTreeSet<_> = installer
        .bindings()
        .expect("bindings")
        .iter()
        .map(|binding| binding.contribution.kind)
        .collect();
    assert!(kinds.contains(&ContributionKind::Server));
    assert!(ask(installer).contains("12345678901234567890123"));
}

/// Only one of the two tests runs in a build, as the module comment requires.
#[cfg(not(feature = "catalog-writer"))]
#[trace("FR-052-AC-5", "FR-060-AC-7")]
#[test]
fn authored_modules_run_from_links_and_their_packages_are_refused() {
    let workspace = Workspace::new();
    let authored = publish(&workspace);
    let published = tree(&workspace.out());
    let consumer = Consumer::new(&workspace, "installed");
    let lock = consumer.resolve(&["demo", "api"]);
    consumer.refused(lock, LifecycleCode::RollbackIncompatible);
    for (directory, _) in authored.values() {
        consumer.link(directory);
        fs::remove_dir_all(directory).expect("remove the author's directory");
    }
    consumer.with_installer(assert_active);
    assert_eq!(tree(&workspace.out()), published);
    assert!(!workspace.path("started").exists());
}

#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to install the published packages"
)]
#[trace("FR-138-AC-2", "FR-138-AC-5", "FR-052-AC-5")]
#[test]
fn authored_modules_install_from_a_local_marketplace_and_changed_packages_do_not() {
    let workspace = Workspace::new();
    let authored = publish(&workspace);
    // The consumer sees only the published directory.
    for (directory, _) in authored.values() {
        fs::remove_dir_all(directory).expect("remove the author's directory");
    }
    let index = workspace.path("out/ix-index.json");

    let published = tree(&workspace.out());
    let consumer = Consumer::new(&workspace, "installed");
    let lock = consumer.resolve(&["demo", "api"]);
    consumer.install(lock, |installer, installed| {
        installed.expect("installation");
        assert_active(installer);
    });
    assert_eq!(tree(&workspace.out()), published);

    let changed = Consumer::new(&workspace, "changed");
    let lock = changed.resolve(&["demo"]);
    let (_, package) = authored.get("demo").expect("package");
    let original = fs::read(package).expect("package bytes");
    let mut bytes = original.clone();
    *bytes.last_mut().expect("package byte") ^= 1;
    fs::write(package, bytes).expect("changed package");
    changed.refused(lock, LifecycleCode::ArtifactMismatch);
    fs::write(package, original).expect("restored package");

    let source = fs::read_to_string(&index).expect("index");
    fs::write(&index, source.replace("starter", "another")).expect("changed index");
    let renamed = Consumer::new(&workspace, "renamed");
    renamed.refused(renamed.resolve(&["api"]), LifecycleCode::AdmissionRejected);
    assert!(!workspace.path("started").exists());
}
