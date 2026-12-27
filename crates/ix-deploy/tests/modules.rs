// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Plans from installed profiles and bundles, and their reauthorization (FR-181).
#![cfg(unix)]
#![forbid(unsafe_code)]

#[path = "../../ix/tests/support/package.rs"]
mod package;
#[path = "../../ix/tests/support/stack.rs"]
mod stack;

use std::collections::{BTreeMap, BTreeSet};
use std::env::consts::{ARCH, OS};
use std::fs;
use std::path::Path;

use ix_deploy::{
    DeployError, DeployErrorCode, ImageOptions, ModuleAuthority, ModulePlanError, ModuleServers,
    Plan,
};
use ix_discovery::PinnedServer;
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, InstallPlan, Installer,
    LifecycleCode, LocalArtifacts, ReceiptAction, Revocation, Uninterrupted,
};
use ix_marketplace::{
    ArtifactDigest, CatalogSource, ContributionKey, ContributionKind, InstallScope, ResolutionLock,
    TargetPlatform,
};
use ix_trace_rs::trace;
use semver::Version;
use serde_json::json;
use tempfile::TempDir;

use package::Published;
use stack::{API_DEFAULTS, STACK, linked_stack, publish_services, publish_stack};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A local catalog and an operator state root.
struct Modules {
    root: TempDir,
    sources: [CatalogSource; 1],
    admission: CanonicalAdmission,
    reservations: BTreeSet<String>,
}

impl Modules {
    fn new() -> Test<Self> {
        let root = TempDir::new()?;
        fs::create_dir(root.path().join("state"))?;
        fs::create_dir(root.path().join("project"))?;
        Ok(Self {
            sources: [package::source(root.path())?],
            admission: CanonicalAdmission::new(
                Version::new(1, 0, 0),
                TargetPlatform::try_new(&format!("{OS}/{ARCH}"))?,
                BTreeSet::new(),
            ),
            reservations: BTreeSet::new(),
            root,
        })
    }

    fn scope(&self) -> Test<InstallScope> {
        Ok(InstallScope::user(&self.root.path().join("state"))?)
    }

    fn project(&self) -> Test<InstallScope> {
        let state = self.root.path().join("state");
        Ok(InstallScope::project(
            &state,
            &self.root.path().join("project"),
        )?)
    }

    /// Run `test` with an installer for one scope.
    fn with<T>(
        &self,
        scope: &InstallScope,
        test: impl FnOnce(&Installer<'_, CanonicalAdmission>, &AuthorityStore) -> Test<T>,
    ) -> Test<T> {
        let artifacts = LocalArtifacts::new(&self.sources);
        let authority = AuthorityStore::new(scope);
        let installer = Installer::new(
            scope.clone(),
            &artifacts,
            &authority,
            Some(&self.admission),
            &self.reservations,
            ArtifactLimits::default(),
        )?;
        test(&installer, &authority)
    }
}

/// Trust and retain the first package and its dependencies.
fn install(
    installer: &Installer<'_, CanonicalAdmission>,
    authority: &AuthorityStore,
    packages: &[&Published],
    activate: bool,
) -> Test {
    let plan = catalog_plan(installer, packages, activate)?;
    let approval = plan.authorize(|_| true)?;
    // Catalog trust also binds the exact source registration.
    authority.trust_install(&plan, &approval)?;
    installer.install(
        &plan,
        &approval,
        None,
        ArtifactAccess::Offline,
        &Uninterrupted,
    )?;
    Ok(())
}

fn catalog_plan(
    installer: &Installer<'_, CanonicalAdmission>,
    packages: &[&Published],
    activate: bool,
) -> Test<InstallPlan> {
    let nodes: Vec<_> = packages.iter().map(|package| &package.node).collect();
    let root = nodes
        .first()
        .and_then(|node| node.pointer("/artifact/module"));
    let plan = installer.scope_plan()?;
    let document = json!({
        "schema_version": 1, "scope": plan.scope(), "platform": format!("{OS}/{ARCH}"),
        "roots": [root], "artifacts": nodes,
    });
    let lock = ResolutionLock::decode(document.to_string().as_bytes(), plan.scope())?;
    Ok(installer.plan(lock, activate, None)?)
}

fn link(
    modules: &Modules,
    installer: &Installer<'_, CanonicalAdmission>,
    authority: &AuthorityStore,
    source: &Path,
    activate: bool,
) -> Test<ArtifactDigest> {
    let candidate = installer.capture_link(source, &Uninterrupted)?;
    let digest = candidate.digest().clone();
    let lock = modules
        .admission
        .link_lock(&modules.scope()?, &candidate, None)?;
    let plan = installer.plan(lock, activate, Some(&candidate))?;
    authority.trust(&plan.requests().collect::<Vec<_>>())?;
    installer.install(
        &plan,
        &plan.authorize(|_| true)?,
        Some(candidate),
        ArtifactAccess::Offline,
        &Uninterrupted,
    )?;
    Ok(digest)
}

fn select(
    installer: &Installer<'_, CanonicalAdmission>,
    kind: ContributionKind,
    name: &str,
) -> Result<ModuleServers, ModulePlanError> {
    let (module, contribution) = ContributionKey::qualified(kind, &format!("{STACK}:{name}"))
        .ok_or_else(|| DeployError::new(DeployErrorCode::Interrupted, "Invalid fixture name."))?;
    ModuleServers::select(installer, &module, &contribution)
}

fn plan(
    installer: &Installer<'_, CanonicalAdmission>,
    servers: &ModuleServers,
) -> Result<Plan, ModulePlanError> {
    servers.plan(
        installer,
        "fixture".to_owned(),
        &BTreeMap::new(),
        &|_| true,
        &ImageOptions {
            namespace: None,
            image_tag: None,
            settings: &BTreeMap::new(),
            auth_audience: None,
            excluded_children: &BTreeSet::new(),
            advertised_versions: &BTreeMap::new(),
        },
    )
}

fn names(plan: &Plan) -> Vec<&str> {
    plan.releases()
        .iter()
        .map(|release| release.key().name().as_str())
        .collect()
}

fn deployment<T>(result: Result<T, ModulePlanError>) -> Option<DeployErrorCode> {
    match result {
        Err(ModulePlanError::Deployment(error)) => Some(error.code()),
        _ => None,
    }
}

fn lifecycle<T>(result: Result<T, ModulePlanError>) -> Option<LifecycleCode> {
    match result {
        Err(ModulePlanError::Lifecycle(error)) => Some(error.code()),
        _ => None,
    }
}

fn assert_profile_bundle_plans(
    installer: &Installer<'_, CanonicalAdmission>,
    digests: [&ArtifactDigest; 2],
) -> Test {
    let profile = plan(
        installer,
        &select(installer, ContributionKind::Profile, "development")?,
    )?;
    assert_eq!(names(&profile), ["api", "store"]);
    for (row, digest) in profile.preview(None)?.into_iter().zip(digests) {
        assert!(
            row.provenance.ends_with(digest.as_str()),
            "{}",
            row.provenance
        );
    }
    let bundle = plan(
        installer,
        &select(installer, ContributionKind::Bundle, "full")?,
    )?;
    assert_eq!(names(&bundle), ["api", "web", "store"]);
    // The direct member adds nothing to the server that the profile configures.
    for release in profile.releases() {
        let same = bundle
            .releases()
            .iter()
            .find(|other| other.key() == release.key())
            .ok_or("the bundle omits a profile server")?;
        assert!(release.intent()? == same.intent()?);
    }
    for (kind, name, expected) in [
        (ContributionKind::Profile, "tools", DeployErrorCode::Invalid),
        (
            ContributionKind::Profile,
            "bare",
            DeployErrorCode::Unavailable,
        ),
        (
            ContributionKind::Profile,
            "broken",
            DeployErrorCode::Invalid,
        ),
        (ContributionKind::Profile, "bomb", DeployErrorCode::Invalid),
        (ContributionKind::Bundle, "clash", DeployErrorCode::Conflict),
    ] {
        let result = select(installer, kind, name).and_then(|servers| plan(installer, &servers));
        assert_eq!(deployment(result), Some(expected), "{name}");
    }
    assert_eq!(
        lifecycle(select(installer, ContributionKind::Bundle, "development")),
        Some(LifecycleCode::ReceiptMissing)
    );
    Ok(())
}

#[test]
#[trace("FR-181-AC-2", "FR-181-AC-3")]
fn linked_profiles_and_bundles_keep_pinned_plans_and_refusals() -> Test {
    let modules = Modules::new()?;
    let stack = modules.root.path().join("linked-stack");
    let newer = modules.root.path().join("linked-newer");
    linked_stack(&stack, "1.0.0", API_DEFAULTS)?;
    linked_stack(&newer, "2.0.0", "layer: newer\n")?;
    modules.with(&modules.scope()?, |installer, authority| {
        let digest = link(&modules, installer, authority, &stack, true)?;
        let inactive = link(&modules, installer, authority, &newer, false)?;
        assert_ne!(digest, inactive);
        assert_profile_bundle_plans(installer, [&digest, &digest])
    })
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer for external catalog dependency receipts"
)]
#[trace(
    "FR-181-AC-2",
    "FR-181-AC-3",
    "FR-181-AC-5",
    "FR-180-AC-1",
    "FR-056-AC-2"
)]
fn profiles_and_bundles_plan_each_pinned_server_once() -> Test {
    let modules = Modules::new()?;
    let directory = modules.root.path();
    let newer = publish_services(directory, "2.0.0")?;
    let services = publish_services(directory, "1.0.0")?;
    let stack = publish_stack(directory, "1.0.0", API_DEFAULTS)?;
    modules.with(&modules.scope()?, |installer, authority| {
        install(installer, authority, &[&stack, &services], true)?;
        // Another retained version of the member's module is never selected.
        install(installer, authority, &[&newer], false)?;

        assert_profile_bundle_plans(installer, [&services.digest, &stack.digest])?;
        let twins = select(installer, ContributionKind::Bundle, "twins")
            .and_then(|servers| plan(installer, &servers));
        assert_eq!(deployment(twins), Some(DeployErrorCode::Conflict));
        Ok(())
    })?;
    let upgrade = publish_stack(directory, "1.1.0", "layer: upgraded\n")?;
    modules.with(&modules.scope()?, |installer, authority| {
        assert_current_receipts(&modules, installer, authority, |upgraded| {
            let package = if upgraded { &upgrade } else { &stack };
            install(installer, authority, &[package, &services], true)?;
            Ok((package.digest.clone(), services.digest.clone()))
        })
    })
}

#[test]
#[cfg(not(feature = "catalog-writer"))]
#[trace("FR-060-AC-7")]
fn external_profile_install_refuses_without_authority_or_receipts() -> Test {
    let modules = Modules::new()?;
    let directory = modules.root.path();
    let services = publish_services(directory, "1.0.0")?;
    let stack = publish_stack(directory, "1.0.0", API_DEFAULTS)?;
    modules.with(&modules.scope()?, |installer, authority| {
        let state = directory.join("state");
        assert!(state.read_dir()?.next().is_none());
        assert!(authority.listing()?.is_empty());
        let plan = catalog_plan(installer, &[&stack, &services], true)?;
        let approved = plan.authorize(|_| true)?;
        let result = installer.install(
            &plan,
            &approved,
            None,
            ArtifactAccess::Offline,
            &Uninterrupted,
        );
        assert_eq!(
            result.err().map(|error| error.code()),
            Some(LifecycleCode::RollbackIncompatible)
        );
        assert!(installer.list()?.is_empty());
        assert!(authority.listing()?.is_empty());
        assert!(state.read_dir()?.next().is_none());
        Ok(())
    })
}

#[test]
#[trace("FR-181-AC-10", "FR-181-AC-5")]
fn a_selected_server_is_planned_alone_without_profile_defaults() -> Test {
    let modules = Modules::new()?;
    let stack = modules.root.path().join("linked-stack");
    linked_stack(&stack, "1.0.0", API_DEFAULTS)?;
    modules.with(&modules.scope()?, |installer, authority| {
        let selected = || {
            select(installer, ContributionKind::Server, "store")
                .and_then(|servers| plan(installer, &servers))
        };
        link(&modules, installer, authority, &stack, false)?;
        assert_eq!(lifecycle(selected()), Some(LifecycleCode::ModuleInactive));
        link(&modules, installer, authority, &stack, true)?;
        let server = selected()?;
        assert_eq!(names(&server), ["store"]);
        let [release] = server.releases() else {
            return Err("one release is expected".into());
        };
        let profile = plan(
            installer,
            &select(installer, ContributionKind::Profile, "development")?,
        )?;
        let configured = profile
            .releases()
            .iter()
            .find(|candidate| candidate.key() == release.key())
            .ok_or("the profile omits store")?;
        assert!(release.intent()? != configured.intent()?);
        let bindings = release
            .authority::<PinnedServer<ModuleAuthority>>()
            .ok_or("the release has no receipt authority")?
            .lease()
            .bindings()
            .iter()
            .map(|binding| {
                (
                    binding.contribution.kind,
                    binding.contribution.name.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(bindings, [(ContributionKind::Server, "store")]);
        assert_eq!(server.authorize(installer)?.len(), 1);
        assert_eq!(
            lifecycle(select(installer, ContributionKind::Server, "development")),
            Some(LifecycleCode::ReceiptMissing)
        );
        Ok(())
    })
}

#[test]
#[trace("FR-181-AC-5", "FR-064-AC-1", "FR-054-AC-2")]
fn a_plan_is_authorized_only_by_the_current_receipts_that_produced_it() -> Test {
    let modules = Modules::new()?;
    let directory = modules.root.path();
    let stack = directory.join("linked-stack");
    let upgrade = directory.join("linked-upgrade");
    linked_stack(&stack, "1.0.0", API_DEFAULTS)?;
    linked_stack(&upgrade, "1.1.0", "layer: upgraded\n")?;
    modules.with(&modules.scope()?, |installer, authority| {
        assert_current_receipts(&modules, installer, authority, |upgraded| {
            let source = if upgraded { &upgrade } else { &stack };
            let digest = link(&modules, installer, authority, source, true)?;
            Ok((digest.clone(), digest))
        })
    })
}

fn assert_current_receipts(
    modules: &Modules,
    installer: &Installer<'_, CanonicalAdmission>,
    authority: &AuthorityStore,
    mut activate: impl FnMut(bool) -> Test<(ArtifactDigest, ArtifactDigest)>,
) -> Test {
    let planned = || -> Test<_> {
        let servers = select(installer, ContributionKind::Bundle, "full")?;
        Ok((plan(installer, &servers)?, servers))
    };
    activate(false)?;
    let (current, servers) = planned()?;
    let bindings = current
        .releases()
        .iter()
        .filter_map(|release| release.authority::<PinnedServer<ModuleAuthority>>())
        .map(|handoff| {
            handoff
                .lease()
                .bindings()
                .iter()
                .map(|binding| binding.contribution.name.as_str())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        bindings,
        [
            &["full", "development", "api"][..],
            &["full", "web"],
            &["full", "development", "store"],
        ]
    );
    assert_eq!(current.authorize(installer)?.len(), 5);
    modules.with(&modules.project()?, |other, _| {
        assert_eq!(
            lifecycle(current.authorize(other)),
            Some(LifecycleCode::ActivationStale)
        );
        Ok(())
    })?;

    let (upgraded_digest, _) = activate(true)?;
    assert_eq!(
        lifecycle(current.authorize(installer)),
        Some(LifecycleCode::ActivationStale)
    );
    assert_eq!(
        lifecycle(plan(installer, &servers)),
        Some(LifecycleCode::ActivationStale)
    );

    let (removed, _) = planned()?;
    assert_eq!(removed.authorize(installer)?.len(), 5);
    let active: Vec<_> = installer
        .list()?
        .into_iter()
        .filter(|row| row.activation.is_some() && row.artifact.digest == upgraded_digest)
        .map(|row| row.receipt)
        .collect();
    assert_eq!(active.len(), 1);
    let removal = installer.receipt_plan(ReceiptAction::Uninstall, &active)?;
    installer.uninstall(&removal, &removal.authorize(|_| true)?, &Uninterrupted)?;
    assert_eq!(
        lifecycle(removed.authorize(installer)),
        Some(LifecycleCode::ActivationStale)
    );

    let (_, member_digest) = activate(true)?;
    let (upgraded, _) = planned()?;
    assert_eq!(upgraded.authorize(installer)?.len(), 5);
    authority.revoke(&Revocation::Artifact(member_digest))?;
    assert_eq!(
        lifecycle(upgraded.authorize(installer)),
        Some(LifecycleCode::TrustDenied)
    );
    assert_eq!(
        lifecycle(select(installer, ContributionKind::Bundle, "full")),
        Some(LifecycleCode::TrustDenied)
    );
    Ok(())
}
