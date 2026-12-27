// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Inert synthetic manifests and operator authority for lifecycle integration tests.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{RwLock, RwLockReadGuard};

use ix_marketplace::execution::OperationGrant;
use ix_marketplace::lifecycle::{
    Admission, AdmissionContext, Admitted, ArtifactAccess, ArtifactLimits, ArtifactOrigin,
    ArtifactProvider, ArtifactRequest, Authority, AuthorityRead, ContributionBinding, FailurePoint,
    Installer, LifecycleCode, LifecycleControl, LifecycleError, LocalArtifacts, Publication,
    ReceiptAction, ReceiptId, RegisteredApproval, TrustId, Uninterrupted,
};
use ix_marketplace::{
    ArtifactDigest, ArtifactIdentity, CatalogCache, CatalogRelease, CatalogSource,
    ContributionDeclaration, InstallScope, Marketplace, ModuleName, ModuleRequest, NativeFetcher,
    ResolutionLock, ResolutionRequest, SearchMode, TargetPlatform,
};
use ix_module::protocol::{Operation, OperationName};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

pub(super) const CHILD_ROOT: &str = "IX_INSTALLER_TEST_ROOT";

/// Packaged script that records its own execution beside itself.
pub(super) const ENTRYPOINT: &str = "bin/run";
pub(super) const STARTED: &str = "started";

pub(super) struct Fixture {
    temporary: TempDir,
    pub(super) root: PathBuf,
    pub(super) catalog: Catalog,
    pub(super) trust: Trust,
    pub(super) admission: FixtureAdmission,
    pub(super) reservations: BTreeSet<String>,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        fs::create_dir(&root).unwrap();
        let directory = temporary.path().join("catalog");
        fs::create_dir(&directory).unwrap();
        let index = directory.join("ix-index.json");
        fs::write(
            &index,
            json!({"schema_version":1,"publisher":"fixture","entries":[]}).to_string(),
        )
        .unwrap();
        let catalog = Catalog::beside(&root);
        Self {
            temporary,
            root,
            catalog,
            trust: Trust::default(),
            admission: FixtureAdmission::default(),
            reservations: BTreeSet::new(),
        }
    }

    pub(super) fn installer(&self) -> Installer<'_, FixtureAdmission> {
        self.catalog
            .installer(&self.trust, &self.admission, &self.reservations)
    }

    pub(super) fn publish(&self, name: &str, version: &str, manifest: Manifest) -> Package {
        self.publish_with(name, version, manifest, &json!([]))
    }

    pub(super) fn publish_with(
        &self,
        name: &str,
        version: &str,
        manifest: Manifest,
        dependencies: &Value,
    ) -> Package {
        let location = format!("{name}-{version}.tar");
        let path = self.catalog.index.with_file_name(&location);
        let bytes = archive(&manifest, false);
        fs::write(&path, &bytes).unwrap();
        let digest = sha(&bytes);
        let kinds: BTreeSet<_> = manifest
            .contributions
            .iter()
            .map(|item| item.key.kind)
            .collect();
        let entry = json!({
            "name":name,"version":version,"contributions":kinds,
            "release":{
                "artifacts":[{"platform":"linux/x86_64","digest":digest,"location":location}],
                "dependencies":dependencies,"contributions":manifest.contributions,
            }
        });
        let mut index: Value =
            serde_json::from_slice(&fs::read(&self.catalog.index).unwrap()).unwrap();
        let entries = index.get_mut("entries").unwrap().as_array_mut().unwrap();
        entries.retain(|item| {
            item.get("name") != Some(&json!(name)) || item.get("version") != Some(&json!(version))
        });
        entries.push(entry);
        fs::write(&self.catalog.index, index.to_string()).unwrap();
        Package {
            name: name.to_owned(),
            version: version.to_owned(),
            digest,
            path,
            manifest,
            index: self.catalog.index.clone(),
        }
    }

    pub(super) fn lock(&self, packages: &[&Package]) -> ResolutionLock {
        self.catalog.lock(packages)
    }

    pub(super) fn lock_with_edges(&self, packages: &[&Package], edges: &[&str]) -> ResolutionLock {
        self.catalog.lock_with_edges(packages, edges)
    }

    /// The sole enrolled scope's lifecycle state directory.
    pub(super) fn scope_directory(&self) -> PathBuf {
        only_child(&self.root.join("module-lifecycle/v1/scopes"))
    }

    /// The manifest inside the sole promoted content object.
    pub(super) fn installed_manifest(&self) -> PathBuf {
        only_child(&self.root.join("module-lifecycle/v1/content")).join("manifest.json")
    }

    /// Rewrites the published index without touching any package bytes.
    pub(super) fn edit_index(&self, edit: impl FnOnce(&mut Value)) {
        let path = &self.catalog.index;
        let mut index: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        edit(&mut index);
        fs::write(path, index.to_string()).unwrap();
    }

    /// The fixture catalog bound to a new independent project under the same state root.
    pub(super) fn project(&self, name: &str) -> Catalog {
        let directory = self.root.with_file_name(name);
        fs::create_dir(&directory).unwrap();
        self.catalog
            .for_scope(InstallScope::project(&self.root, &directory).unwrap())
    }

    pub(super) fn link_dir(&self, name: &str) -> PathBuf {
        self.link_dir_with(name, &Manifest::command("linked"))
    }

    pub(super) fn link_dir_with(&self, name: &str, manifest: &Manifest) -> PathBuf {
        let dir = self.temporary.path().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("payload.txt"), "approved fixture").unwrap();
        fs::create_dir(dir.join("bin")).unwrap();
        fs::write(dir.join(ENTRYPOINT), entrypoint()).unwrap();
        dir
    }
}

#[derive(Clone)]
pub(super) struct Catalog {
    pub(super) index: PathBuf,
    pub(super) assignments: Vec<(
        ix_marketplace::CatalogSourceId,
        ix_marketplace::RootAssignment,
    )>,
    pub(super) source: CatalogSource,
    pub(super) scope: InstallScope,
}

impl Catalog {
    /// Reopens the catalog that [`Fixture::new`] created for a state root.
    pub(super) fn beside(root: &Path) -> Self {
        let index = root.with_file_name("catalog").join("ix-index.json");
        let source = serde_json::from_value(json!({
            "id":"fixture", "publisher":"fixture", "location":{"kind":"local","path":index},
        }))
        .unwrap();
        Self {
            index,
            source,
            assignments: Vec::new(),
            scope: InstallScope::user(root).unwrap(),
        }
    }

    pub(super) fn resolve(&self, root: &str) -> ResolutionLock {
        let cache = CatalogCache::new(self.index.with_extension("cache"));
        let fetcher = NativeFetcher::new();
        let marketplace = Marketplace::try_new([self.source.clone()], cache, fetcher).unwrap();
        let selector = ModuleRequest {
            name: ModuleName::try_new(root).unwrap(),
            publisher: Some(self.source.publisher().clone()),
            version: "*".parse().unwrap(),
            source: Some(self.source.id().clone()),
        };
        marketplace
            .resolve(
                ResolutionRequest {
                    scope: &self.scope,
                    platform: &TargetPlatform::try_new("linux/x86_64").unwrap(),
                    roots: &[selector],
                    pins: &[],
                },
                SearchMode::Refresh,
                1,
            )
            .unwrap()
            .into_lock()
    }

    pub(super) fn for_scope(&self, scope: InstallScope) -> Self {
        Self {
            scope,
            ..self.clone()
        }
    }

    pub(super) fn installer<'a>(
        &'a self,
        trust: &'a Trust,
        admission: &'a FixtureAdmission,
        reservations: &'a BTreeSet<String>,
    ) -> Installer<'a, FixtureAdmission> {
        Installer::new(
            self.scope.clone(),
            self,
            trust,
            Some(admission),
            reservations,
            ArtifactLimits::default(),
        )
        .unwrap()
    }

    pub(super) fn lock(&self, packages: &[&Package]) -> ResolutionLock {
        self.lock_with_edges(packages, &[])
    }

    pub(super) fn lock_with_edges(&self, packages: &[&Package], edges: &[&str]) -> ResolutionLock {
        let root = &packages.first().unwrap().name;
        let artifacts: Vec<_> = packages
            .iter()
            .map(|package| {
                let dependencies: Vec<_> = if &package.name == root {
                    edges
                        .iter()
                        .map(|name| json!(format!("fixture/{name}")))
                        .collect()
                } else {
                    Vec::new()
                };
                json!({"artifact":{
                "source":if package.path.as_os_str().is_empty() { "local-link" } else { "fixture" }, "module":format!("fixture/{}", package.name),
                "version":package.version,"platform":"linux/x86_64","digest":package.digest,
            }, "dependencies":dependencies,"contributions":package.manifest.contributions})
            })
            .collect();
        let document = json!({"schema_version":1,"scope":self.scope,"platform":"linux/x86_64",
            "roots":[format!("fixture/{root}")],"artifacts":artifacts});
        ResolutionLock::decode(document.to_string().as_bytes(), &self.scope).unwrap()
    }
}

impl ArtifactProvider for Catalog {
    fn assignments(
        &self,
    ) -> Result<
        Vec<(
            ix_marketplace::CatalogSourceId,
            ix_marketplace::RootAssignment,
        )>,
        LifecycleError,
    > {
        Ok(self.assignments.clone())
    }

    fn review(&self, request: ArtifactRequest<'_>) -> Option<ix_marketplace::ReviewRecord> {
        LocalArtifacts::new(std::slice::from_ref(&self.source)).review(request)
    }

    fn registration(&self, request: ArtifactRequest<'_>) -> Option<[u8; 32]> {
        LocalArtifacts::new(std::slice::from_ref(&self.source)).registration(request)
    }

    fn release(
        &self,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<CatalogRelease, LifecycleError> {
        LocalArtifacts::new(std::slice::from_ref(&self.source)).release(request, access)
    }

    fn open(
        &self,
        request: ArtifactRequest<'_>,
        access: ArtifactAccess,
    ) -> Result<Box<dyn Read>, LifecycleError> {
        LocalArtifacts::new(std::slice::from_ref(&self.source)).open(request, access)
    }
}

pub(super) struct Package {
    name: String,
    version: String,
    digest: ArtifactDigest,
    pub(super) path: PathBuf,
    manifest: Manifest,
    index: PathBuf,
}

impl Package {
    pub(super) fn linked(digest: &ArtifactDigest) -> Self {
        Self::linked_with(digest, Manifest::command("linked"))
    }

    pub(super) fn linked_with(digest: &ArtifactDigest, manifest: Manifest) -> Self {
        Self::linked_release(digest, "linked", "1.0.0", manifest)
    }

    pub(super) fn linked_release(
        digest: &ArtifactDigest,
        name: &str,
        version: &str,
        manifest: Manifest,
    ) -> Self {
        Self {
            name: name.to_owned(),
            version: version.to_owned(),
            digest: digest.clone(),
            path: PathBuf::new(),
            manifest,
            index: PathBuf::new(),
        }
    }

    pub(super) fn digest(&self) -> &ArtifactDigest {
        &self.digest
    }

    pub(super) fn with_symlink(&self) -> Self {
        self.with_archive(&archive(&self.manifest, true))
    }

    /// Republishes this release with other package bytes under their true digest.
    pub(super) fn with_archive(&self, bytes: &[u8]) -> Self {
        fs::write(&self.path, bytes).unwrap();
        let digest = sha(bytes);
        let mut index: Value = serde_json::from_slice(&fs::read(&self.index).unwrap()).unwrap();
        for item in index.get_mut("entries").unwrap().as_array_mut().unwrap() {
            if item.get("name") == Some(&json!(self.name))
                && item.get("version") == Some(&json!(self.version))
            {
                item.pointer_mut("/release/artifacts/0/digest")
                    .unwrap()
                    .clone_from(&json!(digest));
            }
        }
        fs::write(&self.index, index.to_string()).unwrap();
        Self {
            name: self.name.clone(),
            version: self.version.clone(),
            digest,
            path: self.path.clone(),
            manifest: self.manifest.clone(),
            index: self.index.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    contributions: Vec<ContributionDeclaration>,
}

impl Manifest {
    pub(super) fn command(name: &str) -> Self {
        serde_json::from_value(
            json!({"contributions":[{"key":{"kind":"command","name":name},"members":[]}]}),
        )
        .unwrap()
    }

    /// Keeps the supplied declaration order, which need not be canonical.
    pub(super) fn declaring(contributions: Value) -> Self {
        Self {
            contributions: serde_json::from_value(contributions).unwrap(),
        }
    }

    pub(super) fn profile(owner: &str) -> Self {
        serde_json::from_value(
            json!({"contributions":[{"key":{"kind":"profile","name":"development"},
            "members":[{"module":format!("fixture/{owner}"),"kind":"command","name":owner}]}]}),
        )
        .unwrap()
    }
}

#[derive(Default)]
pub(super) struct FixtureAdmission(AtomicU8);

impl FixtureAdmission {
    pub(super) fn change_projection(&self) {
        self.0.store(1, Ordering::Relaxed);
    }
    pub(super) fn incompatible(&self) {
        self.0.store(2, Ordering::Relaxed);
    }
}

impl Admission for FixtureAdmission {
    type Manifest = Manifest;

    fn admit(
        &self,
        _context: AdmissionContext<'_>,
        _identity: &ArtifactIdentity,
        seal: &Path,
    ) -> Result<Admitted<Self::Manifest>, LifecycleError> {
        let bytes = fs::read(seal.join("manifest.json")).unwrap();
        let manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        let contributions = match self.0.load(Ordering::Relaxed) {
            1 => Manifest::command("changed").contributions,
            2 => {
                return Err(LifecycleError::new(
                    LifecycleCode::IncompatibleCandidate,
                    "Synthetic host incompatibility.",
                ));
            }
            _ => manifest.contributions.clone(),
        };
        Ok(Admitted {
            contributions,
            manifest,
        })
    }
}

#[derive(Default)]
pub(super) struct Trust(RwLock<TrustState>);

#[derive(Default)]
struct TrustState {
    denied_directories: BTreeSet<PathBuf>,
    catalog: BTreeMap<String, Option<TrustId>>,
    provenance: Option<(String, String)>,
    grants: Vec<(String, ContributionBinding, Operation)>,
}

impl Trust {
    pub(super) fn revoke(&self, directory: &Path) {
        self.0
            .write()
            .unwrap()
            .denied_directories
            .insert(directory.to_path_buf());
    }

    pub(super) fn authorize_module(&self, module: &str, authorization: Option<TrustId>) {
        self.0
            .write()
            .unwrap()
            .catalog
            .insert(module.to_owned(), authorization);
    }

    /// Restricts catalog trust to one exact source and publisher.
    #[allow(dead_code, reason = "only tests of the catalog writer restrict trust")]
    pub(super) fn trust_only(&self, source: &str, publisher: &str) {
        self.0.write().unwrap().provenance = Some((source.to_owned(), publisher.to_owned()));
    }

    /// Grants one operation to the entire selected binding.
    pub(super) fn grant(&self, grant: &str, binding: &ContributionBinding, operation: &str) {
        self.0.write().unwrap().grants.push((
            grant.to_owned(),
            binding.clone(),
            self::operation(operation),
        ));
    }

    pub(super) fn revoke_grant(&self, grant: &str) {
        self.0
            .write()
            .unwrap()
            .grants
            .retain(|(name, ..)| name != grant);
    }
}

impl Authority for Trust {
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>, LifecycleError> {
        Ok(Box::new(TrustRead(self.0.read().unwrap())))
    }
}

struct TrustRead<'a>(RwLockReadGuard<'a, TrustState>);

impl AuthorityRead for TrustRead<'_> {
    fn registered_authorization(
        &self,
        request: ArtifactRequest<'_>,
        _approval: &RegisteredApproval,
    ) -> Result<TrustId, LifecycleError> {
        self.authorization(request)
    }

    fn grant(
        &self,
        binding: &ContributionBinding,
        _command: &[String],
        operation: &Operation,
    ) -> Result<OperationGrant, LifecycleError> {
        self.0
            .grants
            .iter()
            .find(|(_, bound, allowed)| bound == binding && allowed == operation)
            .map(|(_, _, allowed)| OperationGrant {
                operation: allowed.clone(),
                audience: "https://catalog.example".to_owned(),
                secret: None,
            })
            .ok_or_else(|| {
                LifecycleError::new(
                    LifecycleCode::CapabilityDenied,
                    "Synthetic grant does not match.",
                )
            })
    }

    fn authorization(&self, request: ArtifactRequest<'_>) -> Result<TrustId, LifecycleError> {
        let identity = request.identity;
        match request.origin {
            ArtifactOrigin::Catalog
                if self
                    .0
                    .provenance
                    .as_ref()
                    .is_some_and(|(source, publisher)| {
                        identity.source.as_str() != source
                            || identity.module.publisher() != publisher
                    }) =>
            {
                Err(LifecycleError::new(
                    LifecycleCode::TrustDenied,
                    "Synthetic trust does not cover this source or publisher.",
                ))
            }
            ArtifactOrigin::Catalog => self
                .0
                .catalog
                .get(request.identity.module.name())
                .copied()
                .unwrap_or(Some(TrustId(1)))
                .ok_or_else(|| {
                    LifecycleError::new(LifecycleCode::TrustDenied, "Synthetic trust was revoked.")
                }),
            ArtifactOrigin::Link { directory } if self.0.denied_directories.contains(directory) => {
                Err(LifecycleError::new(
                    LifecycleCode::TrustDenied,
                    "Synthetic trust was revoked.",
                ))
            }
            ArtifactOrigin::Link { directory } => {
                Ok(TrustId(if directory.ends_with("one") { 2 } else { 3 }))
            }
        }
    }
}

/// Version 1 of a synthetic operation.
pub(super) fn operation(name: &str) -> Operation {
    Operation {
        name: OperationName::try_new(name).unwrap(),
        version: NonZeroU32::MIN,
    }
}

pub(super) struct Fault(pub(super) FailurePoint);

impl LifecycleControl for Fault {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == self.0 {
            Err(io::Error::other("injected lifecycle I/O error"))
        } else {
            Ok(())
        }
    }
}

pub(super) fn add<A: Admission>(
    installer: &Installer<'_, A>,
    lock: ResolutionLock,
    activate: bool,
    control: &dyn LifecycleControl,
) -> Result<Publication, LifecycleError> {
    let plan = installer.plan(lock, activate, None)?;
    let approval = plan.authorize(|_| true)?;
    installer.install(&plan, &approval, None, ArtifactAccess::Offline, control)
}

/// Runs one test of this binary in a new process against an existing state root.
pub(super) fn run_child(test: &str, root: &Path) {
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--test-threads=1"])
        .env(CHILD_ROOT, root)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{report}");
    assert!(report.contains("1 passed"), "{report}");
}

/// Reopens the state root selected by [`run_child`], or does nothing in an ordinary run.
pub(super) fn in_child(run: impl FnOnce(&Path, &Installer<'_, FixtureAdmission>)) {
    let Some(root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) else {
        return;
    };
    let artifacts = LocalArtifacts::new(&[]);
    let trust = Trust::default();
    let admission = FixtureAdmission::default();
    let reservations = BTreeSet::new();
    let installer = Installer::new(
        InstallScope::user(&root).unwrap(),
        &artifacts,
        &trust,
        Some(&admission),
        &reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    run(&root, &installer);
}

fn only_child(directory: &Path) -> PathBuf {
    let mut entries = fs::read_dir(directory).unwrap();
    let path = entries.next().unwrap().unwrap().path();
    assert!(entries.next().is_none(), "{}", directory.display());
    path
}

fn sha(bytes: &[u8]) -> ArtifactDigest {
    ArtifactDigest::try_new(&format!("sha256:{}", hex::encode(Sha256::digest(bytes)))).unwrap()
}

fn entrypoint() -> String {
    format!("#!/bin/sh\n: > \"$(dirname \"$0\")/{STARTED}\"\n")
}

/// Every file under a directory with its bytes.
pub(super) fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = fs::read(&path).unwrap();
                files.insert(path, bytes);
            }
        }
    }
    files
}

fn archive(manifest: &Manifest, symlink: bool) -> Vec<u8> {
    archive_of(
        "manifest.json",
        &serde_json::to_vec(manifest).unwrap(),
        symlink,
    )
}

/// A package that holds one manifest file and the recording entrypoint.
pub(super) fn archive_of(file: &str, bytes: &[u8], symlink: bool) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_size(u64::try_from(bytes.len()).unwrap());
    header.set_mode(0o400);
    tar.append_data(&mut header, file, bytes).unwrap();
    let script = entrypoint();
    let mut header = tar::Header::new_ustar();
    header.set_size(u64::try_from(script.len()).unwrap());
    header.set_mode(0o500);
    tar.append_data(&mut header, ENTRYPOINT, script.as_bytes())
        .unwrap();
    if symlink {
        let mut header = tar::Header::new_ustar();
        header.set_size(0);
        header.set_entry_type(tar::EntryType::Symlink);
        tar.append_link(&mut header, "link", "../outside").unwrap();
    }
    tar.into_inner().unwrap()
}

pub(super) fn receipt_action<A: Admission>(
    installer: &Installer<'_, A>,
    action: ReceiptAction,
    ids: &[ReceiptId],
) -> Result<Publication, LifecycleError> {
    let plan = installer.receipt_plan(action, ids)?;
    let approval = plan.authorize(|_| true)?;
    match action {
        ReceiptAction::Rollback => installer.rollback(&plan, &approval, &Uninterrupted),
        ReceiptAction::Uninstall => installer.uninstall(&plan, &approval, &Uninterrupted),
    }
}
