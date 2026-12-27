// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Listing, pinning and updating of installed modules (FR-188).

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::io::Write;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cli_kit::streams::{DiagnosticFields, Record};
use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, CatalogArtifacts,
    InstallPlan, Installer, LifecycleCause, LifecycleCode, LifecycleError, LocalArtifacts,
    ModuleListing, ModulePins, ModuleStanding, ModuleStatus, ModuleUpdate, ReceiptId, Resolve,
    ScopePlan, Uninterrupted, UpdatePlanning, UpdateSelection, held_for, plan_update, standings,
};
use ix_marketplace::{
    ArtifactIdentity, CatalogError, InstallScope, Marketplace, ModuleId, ModuleName, ModuleRequest,
    NativeFetcher, PublisherId, Resolution, ResolutionRequest, SearchMode, SearchRequest,
    TargetPlatform,
};
use ix_module::manifest::ManifestErrorCode;
use ix_trace_rs::implements;
use semver::{Version, VersionReq};

use crate::diagnostics::{HostError, NEWER_HOST};
use crate::dispatch::{InvocationOutput, write_output};
use crate::lifecycle::{confirm_install, project_directory, write_json};
use crate::marketplace::note_skipped;
use crate::secrets::catalog::{CatalogCredentials, catalog_cache, configured_sources};

type Fetcher = fn() -> NativeFetcher<'static>;

/// What an update or pin request did.
enum UpdateEvent<'a> {
    NothingToMove,
    /// Every newer version needs a newer host.
    AllHeld,
    Updated {
        rollback: &'a [ReceiptId],
        /// Whether the receipts belong to the project scope.
        project: bool,
    },
    Pinned(&'a ModuleId),
    Unpinned(&'a ModuleId),
}

impl fmt::Display for UpdateEvent<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingToMove => f.write_str("No selected module has a newer version."),
            Self::AllHeld => f.write_str("No module was updated."),
            Self::Updated { rollback: [], .. } => f.write_str("Modules are updated."),
            Self::Updated { rollback, project } => {
                f.write_str("Modules are updated. Return to the earlier versions:\n  ix rollback")?;
                if *project {
                    f.write_str(" --project")?;
                }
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
    note_skipped(output, &found.skipped)?;
    for failure in &found.failures {
        output
            .terminal
            .diagnostic(
                Record::warning(
                    "module_catalog_stale",
                    "A catalog source could not be read. Its cached versions are used.",
                )
                .with_fields(DiagnosticFields {
                    subject: Some(failure.source.as_str()),
                    reason: Some(failure.error.code().as_str()),
                    ..DiagnosticFields::default()
                }),
            )
            .map_err(HostError::OutputWrite)?;
    }
    // The snapshots are now in the cache, and a second request could answer differently.
    Ok(SearchMode::Offline)
}

fn select(
    marketplace: &Marketplace<NativeFetcher<'_>>,
    scope: &InstallScope,
    platform: &TargetPlatform,
    mode: SearchMode,
    roots: &[ModuleRequest],
    pins: &[ArtifactIdentity],
) -> Result<Resolution, CatalogError> {
    marketplace.resolve(
        ResolutionRequest {
            scope,
            platform,
            roots,
            pins,
        },
        mode,
        now(),
    )
}

/// The host requirement that keeps a listed version from an update, as the catalog states it.
///
/// A version that works with the installed modules or with the newest ones has none.
#[implements("FR-188-AC-1")]
fn needs_host(
    status: &ModuleStatus,
    available: &Version,
    kept: &[ArtifactIdentity],
    ix: &Version,
    select: impl Fn(&[ModuleRequest], &[ArtifactIdentity]) -> Result<Resolution, CatalogError>,
) -> Result<Option<VersionReq>, HostError> {
    let installed = &status.installed;
    let root = ModuleRequest {
        name: ModuleName::try_new(installed.module.name())?,
        publisher: Some(PublisherId::try_new(installed.module.publisher())?),
        version: VersionReq::parse(&format!("={available}"))
            .map_err(|_| HostError::InvalidInvocation("The catalog lists an invalid version."))?,
        source: Some(installed.source.clone()),
    };
    let pins = kept
        .iter()
        .filter(|artifact| artifact.module != installed.module)
        .cloned()
        .collect::<Vec<_>>();
    let mut unmet = None;
    for pins in [&*pins, &[]] {
        // The versions that an update moves together can be unusable alone.
        let Ok(resolution) = select(std::slice::from_ref(&root), pins) else {
            continue;
        };
        unmet = resolution.unmet_host(ix).cloned();
        if unmet.is_none() {
            break;
        }
    }
    Ok(unmet)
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
            configured_sources(roots.user())?,
            catalog_cache(&roots),
            fetcher().with_credentials(&credentials),
        )?;
        let mode = refresh(&marketplace, args.get_flag("offline"), output)?;
        let admission = crate::installed::admission()?;
        let pins = ModulePins::new(&scope).read()?;
        let select = |wanted: &[ModuleRequest], held: &[ArtifactIdentity]| {
            select(
                &marketplace,
                &scope,
                admission.platform(),
                mode,
                wanted,
                held,
            )
        };
        statuses = standings(&rows, &pins, &|wanted, held| {
            select(wanted, held).map(Resolution::into_lock)
        })?;
        let kept = statuses
            .iter()
            .map(|status| status.installed.clone())
            .collect::<Vec<_>>();
        for status in &mut statuses {
            if let ModuleStanding::Behind { available, .. } = &status.standing {
                let available = available.clone();
                let unmet =
                    needs_host(status, &available, &kept, admission.host_version(), select)?;
                status.standing = ModuleStanding::Behind {
                    available,
                    needs_host: unmet,
                };
            }
        }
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
            ModuleStanding::Behind {
                available,
                needs_host,
            } => {
                let note = if needs_host.is_some() {
                    " needs a newer ix. Run `ix update`."
                } else {
                    ""
                };
                writeln!(
                    text,
                    "{} {} -> {available}{note}",
                    installed.module, installed.version
                )
            }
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
    if args.get_flag("json") {
        return write_json(
            &serde_json::json!({
                "module": module.to_string(),
                "pinned": pinned,
            }),
            output.stdout,
        );
    }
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
    let sources = configured_sources(roots.user())?;
    let cache = catalog_cache(&roots);
    let credentials = CatalogCredentials::new(&roots);
    let packages = fetcher().with_credentials(&credentials);
    let artifacts = CatalogArtifacts::new(
        &sources,
        &cache,
        &packages,
        ArtifactLimits::default(),
        access,
    );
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
    let (baseline, before) = installer.list_snapshot()?;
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
    if before.iter().any(|row| {
        row.activation.is_some()
            && row.party != ix_marketplace::ModuleOrigin::Linked
            && match &selection {
                UpdateSelection::All => true,
                UpdateSelection::One(module) => row.artifact.module == *module,
            }
    }) {
        InstallPlan::check_catalog_install(roots.user())?;
    }
    let marketplace = Marketplace::try_new(
        sources.clone(),
        cache.clone(),
        fetcher().with_credentials(&credentials),
    )?;
    let mode = refresh(&marketplace, args.get_flag("offline"), output)?;
    let pins = ModulePins::new(&scope).read()?;
    let resolver = |wanted: &[ModuleRequest], held: &[ArtifactIdentity]| {
        select(
            &marketplace,
            &scope,
            admission.platform(),
            mode,
            wanted,
            held,
        )
        .map(Resolution::into_lock)
    };
    let statuses = standings(&before, &pins, &resolver)?;
    let change = Change {
        installer: &installer,
        authority: &authority,
        baseline: &baseline,
        before: &before,
        statuses: &statuses,
        selection: &selection,
        access,
    };
    if let Some(event) = change.publish(&resolver, output)? {
        return report(&event, output);
    }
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
            project: scope.project_root().is_some(),
        },
        output,
    )
}

/// One update of the selected modules, up to its publication.
struct Change<'a> {
    installer: &'a Installer<'a, CanonicalAdmission>,
    authority: &'a AuthorityStore,
    baseline: &'a ScopePlan,
    before: &'a [ModuleListing],
    statuses: &'a [ModuleStatus],
    selection: &'a UpdateSelection,
    access: ArtifactAccess,
}

impl Change<'_> {
    /// Install the newest closure that this host admits. Returns the event if nothing changed.
    #[implements("FR-188-AC-5")]
    fn publish(
        &self,
        resolver: &Resolve<'_>,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<Option<UpdateEvent<'static>>, HostError> {
        let mut held = BTreeSet::new();
        let mut refused: Vec<ModuleUpdate> = Vec::new();
        let mut approved: Vec<InstallPlan> = Vec::new();
        loop {
            let update = match plan_update(self.statuses, &held, self.selection, resolver)? {
                UpdatePlanning::NothingToMove if refused.is_empty() => {
                    return Ok(Some(UpdateEvent::NothingToMove));
                }
                UpdatePlanning::NothingToMove => {
                    report_held(&refused, None, output)?;
                    return Ok(Some(UpdateEvent::AllHeld));
                }
                UpdatePlanning::Ready(update) => *update,
            };
            let plan = self
                .installer
                .plan_update(self.baseline, update.lock.clone())?;
            let approval = if !approved.is_empty() && covered(&plan, &approved, self.before) {
                plan.authorize(|_| true)?
            } else {
                confirm_install(output, &plan, self.authority, &heading(&update), None)?
            };
            let Err(error) =
                self.installer
                    .install(&plan, &approval, None, self.access, &Uninterrupted)
            else {
                report_held(&refused, Some(&update), output)?;
                return Ok(None);
            };
            let needs_host = error.cause()
                == Some(LifecycleCause::Manifest(
                    ManifestErrorCode::IncompatibleHost,
                ));
            let count = held.len();
            if needs_host
                && *self.selection == UpdateSelection::All
                && let Some(module) = error.module()
            {
                held.extend(held_for(module, &update.lock, self.statuses));
            }
            if held.len() == count {
                return Err(error.into());
            }
            approved.push(plan);
            refused.push(update);
        }
    }
}

/// Whether the approved plans, with what is already active, cover every artifact of `plan`.
#[implements("FR-188-AC-5")]
fn covered(plan: &InstallPlan, approved: &[InstallPlan], active: &[ModuleListing]) -> bool {
    plan.assignments().iter().all(|item| {
        approved
            .iter()
            .any(|earlier| earlier.assignments().contains(item))
    }) && approved
        .iter()
        .all(|earlier| earlier.scope() == plan.scope())
        && plan.lock().artifacts().iter().all(|node| {
            approved
                .iter()
                .flat_map(|earlier| earlier.lock().artifacts())
                .any(|known| known.identity() == node.identity())
                || active
                    .iter()
                    .any(|row| row.activation.is_some() && row.artifact == *node.identity())
        })
}

/// Name each refused move that the final update does not make.
#[implements("FR-188-AC-5")]
fn report_held(
    refused: &[ModuleUpdate],
    installed: Option<&ModuleUpdate>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<(), HostError> {
    let mut reported = BTreeSet::new();
    for change in refused.iter().flat_map(|update| &update.moves) {
        let Some(from) = &change.from else {
            continue;
        };
        let current = installed
            .and_then(|update| {
                update
                    .moves
                    .iter()
                    .find(|moved| moved.module == change.module)
            })
            .map_or(&from.version, |moved| &moved.to);
        if *current == change.to || !reported.insert((&change.module, &change.to)) {
            continue;
        }
        let module = change.module.to_string();
        let message = format!(
            "{module} {} needs a newer ix. {module} is at {current}.",
            change.to
        );
        output
            .terminal
            .diagnostic(Record::warning("module_update_held", &message).with_fields(
                DiagnosticFields {
                    subject: Some(&module),
                    reason: Some(ManifestErrorCode::IncompatibleHost.as_str()),
                    remedy: Some(NEWER_HOST),
                    ..DiagnosticFields::default()
                },
            ))
            .map_err(HostError::OutputWrite)?;
    }
    Ok(())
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
        configured_sources(roots.user()).ok()?,
        catalog_cache(roots),
        fetcher(),
    )
    .ok()?;
    let platform = crate::installed::admission().ok()?.platform().clone();
    let pins = ModulePins::new(&scope).read().ok()?;
    let statuses = standings(&rows, &pins, &|wanted, held| {
        select(
            &marketplace,
            &scope,
            &platform,
            SearchMode::Offline,
            wanted,
            held,
        )
        .map(Resolution::into_lock)
    })
    .ok()?;
    let behind = statuses
        .iter()
        .filter(|status| matches!(status.standing, ModuleStanding::Behind { .. }))
        .count();
    (behind > 0).then_some(behind)
}
