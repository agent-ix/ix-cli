// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Listing, pinning and updating of installed modules (FR-188).

use std::fmt::{self, Write as _};
use std::io::Write;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cli_kit::streams::Record;
use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, CatalogArtifacts,
    Installer, LifecycleCode, LifecycleError, LocalArtifacts, ModuleListing, ModulePins,
    ModuleStanding, ModuleStatus, ModuleUpdate, ReceiptId, Uninterrupted, UpdatePlanning,
    UpdateSelection, plan_update, standings,
};
use ix_marketplace::{
    ArtifactIdentity, CatalogCache, CatalogError, InstallScope, Marketplace, ModuleId,
    ModuleRequest, NativeFetcher, Resolution, ResolutionLock, ResolutionRequest, SearchMode,
    SearchRequest, TargetPlatform,
};
use ix_trace_rs::implements;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::lifecycle::{confirm_install, project_directory, write_json};
use crate::secrets::catalog::{CatalogCredentials, registry};

type Fetcher = fn() -> NativeFetcher<'static>;

/// What an update or pin request did.
enum UpdateEvent<'a> {
    NothingToMove,
    Updated { rollback: &'a [ReceiptId] },
    Pinned(&'a ModuleId),
    Unpinned(&'a ModuleId),
}

impl fmt::Display for UpdateEvent<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingToMove => f.write_str("No selected module has a newer version."),
            Self::Updated { rollback: [] } => f.write_str("Modules are updated."),
            Self::Updated { rollback } => {
                f.write_str("Modules are updated. Return to the earlier versions:\n  ix rollback")?;
                rollback.iter().try_for_each(|id| write!(f, " {id}"))
            }
            Self::Pinned(module) => write!(f, "{module} is pinned."),
            Self::Unpinned(module) => write!(f, "{module} is no longer pinned."),
        }
    }
}

fn report(
    event: &UpdateEvent<'_>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    write_output(output.stdout, format!("{event}\n").as_bytes())
}

fn selected_scope(args: &ArgMatches, roots: &ConfigRoots) -> Result<InstallScope, HostError> {
    Ok(match project_directory(args, roots)? {
        Some(project) => InstallScope::project(roots.user(), project),
        None => InstallScope::user(roots.user()),
    }?)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Read the active modules without admitting their manifests.
fn installed(scope: &InstallScope) -> Result<Vec<ModuleListing>, LifecycleError> {
    let authority = AuthorityStore::new(scope);
    let artifacts = LocalArtifacts::new(&[]);
    let reservations = crate::routes::reserved_roots();
    Installer::<CanonicalAdmission>::new(
        scope.clone(),
        &artifacts,
        &authority,
        None,
        &reservations,
        ArtifactLimits::default(),
    )?
    .list()
}

/// Fetch every source once, so that later resolutions read one set of snapshots.
fn refresh(
    marketplace: &Marketplace<NativeFetcher<'_>>,
    offline: bool,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<SearchMode, HostError> {
    if offline {
        return Ok(SearchMode::Offline);
    }
    let found = marketplace.search(SearchRequest {
        query: None,
        source: None,
        mode: SearchMode::Refresh,
        now: now(),
    })?;
    if !found.failures.is_empty() {
        output
            .terminal
            .diagnostic(Record::warning(
                "module_catalog_stale",
                "A catalog source could not be read. Its cached versions are used.",
            ))
            .map_err(HostError::OutputWrite)?;
    }
    Ok(SearchMode::CacheFirst)
}

fn resolve(
    marketplace: &Marketplace<NativeFetcher<'_>>,
    scope: &InstallScope,
    platform: &TargetPlatform,
    mode: SearchMode,
    roots: &[ModuleRequest],
    pins: &[ArtifactIdentity],
) -> Result<ResolutionLock, CatalogError> {
    marketplace
        .resolve(
            ResolutionRequest {
                scope,
                platform,
                roots,
                pins,
            },
            mode,
            now(),
        )
        .map(Resolution::into_lock)
}

/// List the modules that are behind or pinned, changing nothing.
#[implements("FR-188-AC-1", "FR-188-AC-4")]
pub(crate) fn outdated(
    args: &ArgMatches,
    fetcher: Fetcher,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let roots = crate::config::invocation_roots(args)?;
    let scope = selected_scope(args, &roots)?;
    let rows = if roots.user().is_dir() {
        installed(&scope)?
    } else {
        Vec::new()
    };
    let mut statuses = Vec::new();
    if !rows.is_empty() {
        let credentials = CatalogCredentials::new(&roots);
        let marketplace = Marketplace::try_new(
            registry(roots.user()).list()?,
            CatalogCache::new(roots.cache().join("marketplace")),
            fetcher().with_credentials(&credentials),
        )?;
        let mode = refresh(&marketplace, args.get_flag("offline"), output)?;
        let platform = crate::installed::admission()?.platform().clone();
        let pins = ModulePins::new(&scope).read()?;
        statuses = standings(&rows, &pins, &|wanted, held| {
            resolve(&marketplace, &scope, &platform, mode, wanted, held)
        })?;
    }
    statuses.retain(|status| {
        matches!(
            status.standing,
            ModuleStanding::Behind { .. } | ModuleStanding::Pinned
        )
    });
    if args.get_flag("json") {
        return write_json(&statuses, output.stdout);
    }
    write_output(output.stdout, listing(&statuses).as_bytes())
}

fn listing(statuses: &[ModuleStatus]) -> String {
    let mut text = String::new();
    for status in statuses {
        let installed = &status.installed;
        let _ = match &status.standing {
            ModuleStanding::Behind { available } => writeln!(
                text,
                "{} {} -> {available}",
                installed.module, installed.version
            ),
            ModuleStanding::Pinned => {
                writeln!(text, "{} {} pinned", installed.module, installed.version)
            }
            ModuleStanding::Current | ModuleStanding::Unlisted => Ok(()),
        };
    }
    if text.is_empty() {
        text.push_str("No installed module has a newer version.\n");
    }
    text
}

/// Keep or release one active module.
#[implements("FR-188-AC-4")]
pub(crate) fn pin(
    args: &ArgMatches,
    pinned: bool,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let roots = crate::config::invocation_roots(args)?;
    let module = module_argument(args)?.ok_or(HostError::InvalidInvocation(
        "Expected a module as publisher/name.",
    ))?;
    let scope = crate::lifecycle::installed_scope(args, &roots)?;
    let pins = ModulePins::new(&scope);
    // A removed module can still be released.
    if pinned
        && !installed(&scope)?
            .iter()
            .any(|row| row.activation.is_some() && row.artifact.module == module)
    {
        return Err(not_installed().into());
    }
    pins.set(module.clone(), pinned)?;
    let event = if pinned {
        UpdateEvent::Pinned(&module)
    } else {
        UpdateEvent::Unpinned(&module)
    };
    report(&event, output)
}

fn module_argument(args: &ArgMatches) -> Result<Option<ModuleId>, HostError> {
    args.get_one::<String>("module")
        .map(|value| {
            value
                .parse::<ModuleId>()
                .map_err(|_| HostError::InvalidInvocation("Expected a module as publisher/name."))
        })
        .transpose()
}

const fn not_installed() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ReceiptMissing,
        "The module is not installed in the selected scope.",
    )
}

/// Present the whole update, ask once and publish one activation.
#[implements("FR-188-AC-2", "FR-188-AC-3", "FR-188-AC-5")]
pub(crate) fn update(
    args: &ArgMatches,
    fetcher: Fetcher,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let roots = crate::config::invocation_roots(args)?;
    let selection = module_argument(args)?.map_or(UpdateSelection::All, UpdateSelection::One);
    if !roots.user().is_dir() {
        return match selection {
            UpdateSelection::All => report(&UpdateEvent::NothingToMove, output),
            UpdateSelection::One(_) => Err(not_installed().into()),
        };
    }
    let scope = selected_scope(args, &roots)?;
    let access = if args.get_flag("offline") {
        ArtifactAccess::Offline
    } else {
        ArtifactAccess::Online
    };
    let authority = AuthorityStore::new(&scope);
    let sources = registry(roots.user()).list()?;
    let cache = CatalogCache::new(roots.cache().join("marketplace"));
    let credentials = CatalogCredentials::new(&roots);
    let packages = fetcher().with_credentials(&credentials);
    let artifacts = CatalogArtifacts::new(&sources, &cache, &packages, ArtifactLimits::default());
    let reservations = crate::routes::reserved_roots();
    let admission = crate::installed::admission()?;
    let installer = Installer::new(
        scope.clone(),
        &artifacts,
        &authority,
        Some(&admission),
        &reservations,
        ArtifactLimits::default(),
    )?;
    let before = installer.list()?;
    if let UpdateSelection::One(module) = &selection
        && !before
            .iter()
            .any(|row| row.activation.is_some() && row.artifact.module == *module)
    {
        return Err(not_installed().into());
    }
    if before.is_empty() {
        return report(&UpdateEvent::NothingToMove, output);
    }
    let marketplace = Marketplace::try_new(
        sources.clone(),
        cache.clone(),
        fetcher().with_credentials(&credentials),
    )?;
    let mode = refresh(&marketplace, args.get_flag("offline"), output)?;
    let pins = ModulePins::new(&scope).read()?;
    let resolver = |wanted: &[ModuleRequest], held: &[ArtifactIdentity]| {
        resolve(
            &marketplace,
            &scope,
            admission.platform(),
            mode,
            wanted,
            held,
        )
    };
    let statuses = standings(&before, &pins, &resolver)?;
    let update = match plan_update(&statuses, &selection, &resolver)? {
        UpdatePlanning::NothingToMove => return report(&UpdateEvent::NothingToMove, output),
        UpdatePlanning::Ready(update) => update,
    };
    let heading = heading(&update);
    let plan = installer.plan(update.lock, true, None)?;
    let approval = confirm_install(output, &plan, &authority, &heading, None)?;
    installer.install(&plan, &approval, None, access, &Uninterrupted)?;
    // A dependant gets a new receipt without a new version, so compare receipts.
    let after = installer.list()?;
    let rollback: Vec<_> = before
        .iter()
        .filter(|row| {
            row.activation.is_some()
                && !after
                    .iter()
                    .any(|new| new.activation.is_some() && new.receipt == row.receipt)
        })
        .map(|row| row.receipt)
        .collect();
    report(
        &UpdateEvent::Updated {
            rollback: &rollback,
        },
        output,
    )
}

/// Every move and pin, ahead of the trust statements of the install plan.
fn heading(update: &ModuleUpdate) -> String {
    let mut text = String::new();
    for change in &update.moves {
        let _ = match &change.from {
            Some(from) => write!(
                text,
                "Update {} {} -> {}. ",
                change.module, from.version, change.to
            ),
            None => write!(text, "Add {} {}. ", change.module, change.to),
        };
    }
    for held in &update.pinned {
        let _ = write!(text, "Pinned: {} {}. ", held.module, held.version);
    }
    text
}

/// Count the user modules behind the cached catalog, contacting no source.
#[implements("FR-188-AC-6")]
pub(crate) fn cached_behind(roots: &ConfigRoots, fetcher: Fetcher) -> Option<usize> {
    if !roots.user().is_dir() {
        return None;
    }
    let scope = InstallScope::user(roots.user()).ok()?;
    let rows = installed(&scope).ok()?;
    let marketplace = Marketplace::try_new(
        registry(roots.user()).list().ok()?,
        CatalogCache::new(roots.cache().join("marketplace")),
        fetcher(),
    )
    .ok()?;
    let platform = crate::installed::admission().ok()?.platform().clone();
    let pins = ModulePins::new(&scope).read().ok()?;
    let statuses = standings(&rows, &pins, &|wanted, held| {
        resolve(
            &marketplace,
            &scope,
            &platform,
            SearchMode::Offline,
            wanted,
            held,
        )
    })
    .ok()?;
    let behind = statuses
        .iter()
        .filter(|status| matches!(status.standing, ModuleStanding::Behind { .. }))
        .count();
    (behind > 0).then_some(behind)
}
