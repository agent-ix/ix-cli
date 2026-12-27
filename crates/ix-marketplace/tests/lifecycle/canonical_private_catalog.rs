// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;
use std::path::PathBuf;

use ix_marketplace::execution::{ModuleRegistry, child_environment};
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, CatalogArtifacts,
    InstalledModules, Installer, LifecycleCause, LifecycleCode, ModuleHost, NoModuleSecrets,
    Uninterrupted,
};
use ix_marketplace::{
    CatalogCache, CatalogError, CatalogErrorCode, CatalogFetcher, CatalogSource, CatalogSourceId,
    HttpsEndpoint, Marketplace, ModuleName, ModuleOrigin, ModuleRequest, OFFICIAL_PUBLISHER,
    PackageFetcher, PackageLocation, PackageRelease, PublisherId, ResolutionLock,
    ResolutionRequest, SearchMode, SourceLocation, TargetPlatform,
};
use ix_module::manifest::ManifestErrorCode;
use serde_json::json;

use super::{MANIFEST, TOOL, admission};
use crate::fixture::{Fixture, Manifest, archive_of};

#[derive(Clone)]
struct PrivateTransport {
    source: CatalogSource,
    index: PathBuf,
    package: PathBuf,
}

impl CatalogFetcher for PrivateTransport {
    fn fetch(&self, source: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        assert_eq!(source, &self.source);
        Ok(fs::read(&self.index).unwrap())
    }
}

impl PackageFetcher for PrivateTransport {
    fn fetch_package(
        &self,
        source: &CatalogSource,
        location: &PackageLocation,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        assert_eq!(source, &self.source);
        assert_eq!(location.as_str(), "tool-1.0.0.tar");
        let bytes = fs::read(&self.package).unwrap();
        if bytes.len() > limit {
            return Err(CatalogError::new(
                CatalogErrorCode::IndexTooLarge,
                "Package limit",
            ));
        }
        Ok(bytes)
    }

    fn fetch_release_asset(
        &self,
        _: &PackageRelease,
        _: &PackageLocation,
        _: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        panic!("the index names no GitHub release")
    }
}

struct PrivateCatalog {
    sources: [CatalogSource; 1],
    cache: CatalogCache,
    transport: PrivateTransport,
}

impl PrivateCatalog {
    fn new(site: &Fixture, root: &str) -> Self {
        let address = HttpsEndpoint::try_new("https://tools.example.test/catalog.json").unwrap();
        let source = CatalogSource::new(
            CatalogSourceId::try_new("trusted-tools").unwrap(),
            PublisherId::try_new(OFFICIAL_PUBLISHER).unwrap(),
            SourceLocation::Private {
                endpoint: address.clone(),
                credential: None,
            },
        );
        let module = TOOL
            .replace("fixture/tool", &format!("{OFFICIAL_PUBLISHER}/tool"))
            .replace("root = \"tool\"", &format!("root = \"{root}\""));
        let package = site
            .publish("tool", "1.0.0", Manifest::command(root))
            .with_archive(&archive_of(MANIFEST, module.as_bytes(), false));
        site.edit_index(|index| index["publisher"] = json!(OFFICIAL_PUBLISHER));
        Self {
            sources: [source.clone()],
            cache: CatalogCache::new(site.root.with_file_name("private-index-cache"))
                .with_assignment_policy(vec![address], ["install".to_owned()].into()),
            transport: PrivateTransport {
                source,
                index: site.catalog.index.clone(),
                package: package.path,
            },
        }
    }

    fn refresh(
        &self,
        site: &Fixture,
        root: &str,
        environment: &[&str],
        now: u64,
    ) -> ResolutionLock {
        site.edit_index(|index| {
            index["assignments"] = json!([{
                "root":root,
                "module":format!("{OFFICIAL_PUBLISHER}/tool"),
                "environment":environment,
            }]);
        });
        let source = &self.sources[0];
        let marketplace = Marketplace::try_new(
            self.sources.clone(),
            self.cache.clone(),
            self.transport.clone(),
        )
        .unwrap();
        marketplace
            .resolve(
                ResolutionRequest {
                    scope: &site.catalog.scope,
                    platform: &TargetPlatform::try_new("linux/x86_64").unwrap(),
                    roots: &[ModuleRequest {
                        name: ModuleName::try_new("tool").unwrap(),
                        publisher: Some(source.publisher().clone()),
                        version: "*".parse().unwrap(),
                        source: Some(source.id().clone()),
                    }],
                    pins: &[],
                },
                SearchMode::Refresh,
                now,
            )
            .unwrap()
            .into_lock()
    }

    fn provider(&self) -> CatalogArtifacts<'_, PrivateTransport> {
        CatalogArtifacts::new(
            &self.sources,
            &self.cache,
            &self.transport,
            ArtifactLimits::default(),
            ArtifactAccess::Offline,
        )
    }
}

fn governed<'a>(
    site: &'a Fixture,
    adapter: &'a CanonicalAdmission,
    trust: &'a AuthorityStore,
    provider: &'a CatalogArtifacts<'_, PrivateTransport>,
) -> Installer<'a, CanonicalAdmission> {
    Installer::new(
        site.catalog.scope.clone(),
        provider,
        trust,
        Some(adapter),
        &site.reservations,
        ArtifactLimits::default(),
    )
    .unwrap()
}

/// A fresh host composes the environment from the selected receipt.
fn visible_variables(site: &Fixture) -> Vec<String> {
    let scope = &site.catalog.scope;
    let installed = InstalledModules::compose(
        ModuleHost {
            authority: AuthorityStore::new(scope),
            admission: admission(&[]),
            reserved_roots: site.reservations.clone(),
            limits: ArtifactLimits::default(),
            secrets: Box::new(NoModuleSecrets),
        },
        std::slice::from_ref(scope),
    );
    let mut registry = ModuleRegistry::new(site.reservations.clone());
    installed.register(&mut registry).unwrap();
    let command = registry.command("tool").unwrap().unwrap();
    let permitted = command
        .assigned_environment()
        .iter()
        .map(ix_marketplace::VariablePattern::as_str)
        .collect::<Vec<_>>();
    let names = ["METER_HOME", "EXTRA", "UNRELATED_CREDENTIAL", "METEROTHER"];
    child_environment(
        names.map(|name| (name.into(), "value".into())),
        None,
        &permitted,
    )
    .into_iter()
    .map(|(name, _)| name.into_string().unwrap())
    .collect()
}

pub(super) fn command_variables_follow_the_approved_receipt() {
    let site = Fixture::new();
    let catalog = PrivateCatalog::new(&site, "tool");
    let lock = catalog.refresh(&site, "tool", &["METER_*"], 1);
    let trust = AuthorityStore::new(&site.catalog.scope);
    let adapter = admission(&[]);
    let provider = catalog.provider();
    let installer = governed(&site, &adapter, &trust, &provider);

    let first = installer.plan(lock.clone(), true, None).unwrap();
    assert_eq!(
        first.party(first.lock().artifacts()[0].identity()),
        ModuleOrigin::FirstParty
    );
    assert_eq!(first.assignments()[0].environment[0].as_str(), "METER_*");
    let consent = first.authorize(|_| true).unwrap();
    trust.trust_install(&first, &consent).unwrap();
    let installed = installer
        .install(
            &first,
            &consent,
            None,
            ArtifactAccess::Online,
            &Uninterrupted,
        )
        .unwrap();
    assert_eq!(visible_variables(&site), vec!["METER_HOME"]);

    let refreshed_lock = catalog.refresh(&site, "tool", &["METER_*", "EXTRA"], 2);
    assert_eq!(refreshed_lock, lock);
    let refreshed_provider = catalog.provider();
    let installer = governed(&site, &adapter, &trust, &refreshed_provider);
    let changed = installer.plan(refreshed_lock, true, None).unwrap();
    assert_eq!(changed.assignments()[0].environment.len(), 2);
    assert!(changed.authorize(|_| false).is_err());
    let stale = installer
        .install(
            &first,
            &consent,
            None,
            ArtifactAccess::Online,
            &Uninterrupted,
        )
        .unwrap_err();
    assert_eq!(stale.code(), LifecycleCode::ApprovalRequired);
    let before = installer.list().unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].receipt, installed.receipts[0]);
    assert_eq!(before[0].assignments, first.assignments());
    assert_eq!(visible_variables(&site), vec!["METER_HOME"]);

    let approved = changed.authorize(|_| true).unwrap();
    trust.trust_install(&changed, &approved).unwrap();
    let updated = installer
        .install(
            &changed,
            &approved,
            None,
            ArtifactAccess::Online,
            &Uninterrupted,
        )
        .unwrap();
    assert_ne!(updated.receipts, installed.receipts);
    let rows = installer.list().unwrap();
    let running = rows.iter().find(|item| item.activation.is_some()).unwrap();
    assert_eq!(running.receipt, updated.receipts[0]);
    assert_eq!(running.assignments, changed.assignments());
    assert_eq!(visible_variables(&site), vec!["METER_HOME", "EXTRA"]);

    let impostor = site.link_dir("unassigned");
    fs::write(impostor.join(MANIFEST), TOOL).unwrap();
    let link = installer.capture_link(&impostor, &Uninterrupted).unwrap();
    let impostor_lock = adapter.link_lock(&site.catalog.scope, &link, None).unwrap();
    let denied = installer
        .plan(impostor_lock, true, Some(&link))
        .unwrap_err();
    assert_eq!(
        denied.cause(),
        Some(LifecycleCause::Manifest(ManifestErrorCode::ReservedRoute))
    );
}

pub(super) fn an_occupied_root_preserves_the_active_module() {
    let site = Fixture::new();
    let catalog = PrivateCatalog::new(&site, "meter");
    let provider = catalog.provider();
    let adapter = admission(&[]);
    let trust = AuthorityStore::new(&site.catalog.scope);
    let installer = governed(&site, &adapter, &trust, &provider);
    let directory = site.link_dir("prior-meter");
    let first = TOOL
        .replace("fixture/tool", "fixture/first")
        .replace("root = \"tool\"", "root = \"meter\"");
    fs::write(directory.join(MANIFEST), first).unwrap();
    let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
    let lock = adapter.link_lock(&site.catalog.scope, &link, None).unwrap();
    let plan = installer.plan(lock, true, Some(&link)).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    trust.trust(&plan.requests().collect::<Vec<_>>()).unwrap();
    let previous = installer
        .install(
            &plan,
            &approval,
            Some(link),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();

    let lock = catalog.refresh(&site, "meter", &["METER_HOME"], 1);
    let provider = catalog.provider();
    let installer = governed(&site, &adapter, &trust, &provider);
    let plan = installer.plan(lock, true, None).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    trust.trust_install(&plan, &approval).unwrap();
    let failure = installer
        .install(
            &plan,
            &approval,
            None,
            ArtifactAccess::Online,
            &Uninterrupted,
        )
        .unwrap_err();
    assert_eq!(failure.cause(), Some(LifecycleCause::RouteConflict));
    assert_eq!(failure.code(), LifecycleCode::ActivationRejected);
    assert_eq!(failure.module().unwrap().to_string(), "fixture/first");
    let rows = installer.list().unwrap();
    let live: Vec<_> = rows
        .into_iter()
        .filter(|row| row.activation.is_some())
        .map(|row| row.receipt)
        .collect();
    assert_eq!(live, previous.receipts);
    let binding = installer.bindings().unwrap().pop().unwrap();
    assert_eq!(binding.receipt, previous.receipts[0]);
    assert!(installer.authorize(&binding).is_ok());
}
