// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Built-in module administration for the base distribution.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::Record;
use ix_config::ConfigRoots;
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, ArtifactOrigin, Authority, AuthorityStore, CanonicalAdmission,
    CatalogArtifacts, GenerationId, HistoryReason, InstallApproval, InstallPlan, Installer,
    LifecycleCode, LifecycleError, LocalArtifacts, ModuleListing, ModuleReport, Publication,
    ReceiptAction, ReceiptApproval, ReceiptId, ReceiptPlan, ReceiptState, ScopePlan, Uninterrupted,
};
use ix_marketplace::{
    ApprovedRelease, ContributionKind, InstallScope, LockedArtifact, Marketplace, ModuleName,
    ModuleRequest, NativeFetcher, PublisherId, ResolutionLock, ResolutionRequest, SearchMode,
    TargetPlatform,
};
use ix_trace_rs::implements;
use ix_ui::{Prompt, PromptAnswer, PromptKind};
use semver::VersionReq;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::events::AppEvents;
use crate::marketplace::note_skipped;
use crate::secrets::catalog::{CatalogCredentials, catalog_cache, configured_sources};

const APPROVED_RELEASE_VARIABLE: &str = "IX_APPROVED_RELEASE";

pub(crate) fn selected(path: &[&str]) -> bool {
    matches!(
        path,
        ["modules" | "install" | "link" | "rollback" | "uninstall"]
            | [
                "modules",
                "authority" | "grant" | "lock" | "pin" | "repair" | "revoke" | "unpin"
            ]
    )
}

#[implements(
    "FR-115-AC-1",
    "FR-119-AC-1",
    "FR-119-AC-3",
    "FR-063-AC-8",
    "FR-133-AC-6"
)]
pub(crate) fn run(
    path: &[&str],
    args: &ArgMatches,
    fetcher: fn() -> NativeFetcher<'static>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    match path {
        ["modules"] if args.get_flag("outdated") => {
            return crate::module_updates::outdated(args, fetcher, output);
        }
        ["modules", "lock"] => return crate::module_lock::run(args, fetcher, output),
        ["modules", "pin"] => return crate::module_updates::pin(args, true, output),
        ["modules", "unpin"] => return crate::module_updates::pin(args, false, output),
        _ => {}
    }
    let roots = crate::config::invocation_roots(args)?;
    let project = project_directory(args, &roots)?;
    if path == ["install"]
        || (path == ["link"] && args.get_one::<PathBuf>("dependency-lock").is_some())
    {
        InstallPlan::check_catalog_install(roots.user())?;
    }
    if matches!(path, ["install" | "link"]) {
        std::fs::create_dir_all(roots.user()).map_err(|_| inaccessible())?;
    }
    let exists = roots.user().try_exists().map_err(|_| inaccessible())?;
    // Without state there is nothing to list or recover.
    if matches!(path, ["modules"] | ["modules", "repair"]) && !exists {
        return if path.len() == 1 {
            listings(&[], args.get_flag("json"), output.stdout)
        } else {
            publication(
                &Publication {
                    generation: GenerationId::default(),
                    phase: ix_marketplace::lifecycle::CommitPhase::Unchanged,
                    receipts: Vec::new(),
                },
                args.get_flag("json"),
                output.stdout,
            )
        };
    }
    let scope = match project {
        Some(project) => InstallScope::project(roots.user(), project),
        None => InstallScope::user(roots.user()),
    }?;
    let json = args.get_flag("json");
    let authority = AuthorityStore::new(&scope);
    // Listing, recovery and removal must work for a manifest this host cannot admit.
    let artifacts = LocalArtifacts::new(&[]);
    let reservations = crate::routes::reserved_roots();
    let installer = Installer::<CanonicalAdmission>::new(
        scope.clone(),
        &artifacts,
        &authority,
        None,
        &reservations,
        ArtifactLimits::default(),
    )?;
    match path {
        ["modules"] => {
            let mut events = AppEvents::default();
            let result = installer.observed(&mut events).list();
            listed_report(&events, result, json, output.stdout)
        }
        ["modules", "repair"] => {
            let restored = authority.repair();
            let mut events = AppEvents::default();
            let recovered = installer.observed(&mut events).repair(&Uninterrupted);
            if restored? {
                output
                    .terminal
                    .diagnostic(Record::warning(
                        "module_authority_repaired",
                        "Restored the missing lock of the module authority record. Its decisions apply again.",
                    ))
                    .map_err(HostError::OutputWrite)?;
            }
            published_report(&events, recovered, json, output.stdout)
        }
        ["modules", "authority"] => crate::authority::list(&authority, json, output.stdout),
        ["modules", "revoke"] => crate::authority::revoke(&authority, args, output),
        ["uninstall"] => {
            let selected = installer.with_dependent_bundles(&receipt_ids(args)?)?;
            let plan = installer.receipt_plan(ReceiptAction::Uninstall, &selected)?;
            let approval = confirm_receipts(output, &plan)?;
            let mut events = AppEvents::default();
            let result =
                installer
                    .observed(&mut events)
                    .uninstall(&plan, &approval, &Uninterrupted);
            published_report(&events, result, json, output.stdout)
        }
        _ => change(path, args, &roots, &scope, fetcher, output),
    }
}

/// Returns the project whose installation scope `--project` selects.
pub(crate) fn project_directory<'a>(
    args: &ArgMatches,
    roots: &'a ConfigRoots,
) -> Result<Option<&'a Path>, HostError> {
    if !args.get_flag("project") {
        return Ok(None);
    }
    roots
        .project()
        .ok_or(HostError::InvalidInvocation(
            "Project scope is unavailable when project configuration is disabled.",
        ))?
        .parent()
        .map(Some)
        .ok_or(HostError::InvalidInvocation(
            "The project directory is unavailable.",
        ))
}

/// Returns the selected scope of an operation that uses an installed module.
pub(crate) fn installed_scope(
    args: &ArgMatches,
    roots: &ConfigRoots,
) -> Result<InstallScope, HostError> {
    let project = project_directory(args, roots)?;
    let state = roots.user();
    if !state.is_dir() {
        return Err(LifecycleError::new(
            LifecycleCode::ReceiptMissing,
            "The module is not installed in the selected scope.",
        )
        .into());
    }
    Ok(match project {
        Some(project) => InstallScope::project(state, project),
        None => InstallScope::user(state),
    }?)
}

/// Run an operation that requires canonical admission.
fn change(
    path: &[&str],
    args: &ArgMatches,
    roots: &ConfigRoots,
    scope: &InstallScope,
    fetcher: fn() -> NativeFetcher<'static>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let authority = AuthorityStore::new(scope);
    let sources = if matches!(path, ["install" | "link"]) {
        configured_sources(roots.user())?
    } else {
        Vec::new()
    };
    let cache = catalog_cache(roots);
    let credentials = CatalogCredentials::new(roots);
    let packages = fetcher().with_credentials(&credentials);
    let access = artifact_access(path == ["install"] && args.get_flag("offline"));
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
    let activate = || !args.get_flag("inactive");
    match path {
        ["modules", "grant"] => {
            return crate::authority::grant(&installer, &authority, args, output);
        }
        ["rollback"] => {
            let plan = installer.receipt_plan(ReceiptAction::Rollback, &receipt_ids(args)?)?;
            let approval = confirm_receipts(output, &plan)?;
            let mut events = AppEvents::default();
            let result = installer
                .observed(&mut events)
                .rollback(&plan, &approval, &Uninterrupted);
            return published_report(&events, result, args.get_flag("json"), output.stdout);
        }
        ["install"] => {
            let lock = if let Some(path) = args.get_one::<PathBuf>("lock") {
                ResolutionLock::read_file(path, scope)?
            } else {
                let marketplace = Marketplace::try_new(
                    sources.clone(),
                    cache.clone(),
                    fetcher().with_credentials(&credentials),
                )?;
                resolve(
                    args,
                    scope,
                    admission.platform(),
                    &marketplace,
                    access,
                    output,
                )?
            };
            let plan = installer.plan(lock, activate(), None)?;
            let approval =
                confirm_install(output, &plan, &authority, "", approved_release()?.as_ref())?;
            let mut events = AppEvents::default();
            let result = installer.observed(&mut events).install(
                &plan,
                &approval,
                None,
                access,
                &Uninterrupted,
            );
            return catalog_install_report(&events, result, args.get_flag("json"), output.stdout);
        }
        ["link"] => {
            let directory = args
                .get_one::<PathBuf>("directory")
                .ok_or(HostError::InvalidInvocation("A directory is required."))?;
            let dependencies = args
                .get_one::<PathBuf>("dependency-lock")
                .map(|path| ResolutionLock::read_file(path, scope))
                .transpose()?;
            let link = installer.capture_link(directory, &Uninterrupted)?;
            let lock = admission.link_lock(scope, &link, dependencies.as_ref())?;
            let plan = installer.plan(lock, activate(), Some(&link))?;
            // A directory can claim any release, so no advance approval applies to it.
            let approval = confirm_install(output, &plan, &authority, "", None)?;
            let mut events = AppEvents::default();
            let result = installer.observed(&mut events).install(
                &plan,
                &approval,
                Some(link),
                ArtifactAccess::Online,
                &Uninterrupted,
            );
            return published_report(&events, result, args.get_flag("json"), output.stdout);
        }
        _ => return Err(HostError::UnknownCommand),
    }
}

fn published_report(
    events: &AppEvents,
    result: Result<Publication, LifecycleError>,
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let report = events.module_report().ok_or(HostError::InvalidInvocation(
        "Module lifecycle did not emit a terminal report.",
    ))?;
    if json {
        let exit = write_json(report, stdout)?;
        return result.map(|_| exit).map_err(HostError::from);
    }
    match (report, result) {
        (ModuleReport::Published(value), Ok(_)) => publication(value, false, stdout),
        (ModuleReport::Failed { .. }, Err(error)) => Err(error.into()),
        (_, Err(error)) => Err(error.into()),
        (_, Ok(_)) => Err(HostError::InvalidInvocation(
            "Module lifecycle emitted a mismatched terminal report.",
        )),
    }
}

fn catalog_install_report(
    events: &AppEvents,
    result: Result<Publication, LifecycleError>,
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let report = events.module_report().ok_or(HostError::InvalidInvocation(
        "Module lifecycle did not emit a terminal report.",
    ))?;
    if json {
        let exit = write_json(report, stdout)?;
        return result.map(|_| exit).map_err(HostError::from);
    }
    match (report, result) {
        (ModuleReport::Installed(report), Ok(_)) => {
            publication(report.publication(), false, stdout)
        }
        (ModuleReport::Failed { .. }, Err(error)) => Err(error.into()),
        (_, Err(error)) => Err(error.into()),
        (_, Ok(_)) => Err(HostError::InvalidInvocation(
            "Module lifecycle emitted a mismatched terminal report.",
        )),
    }
}

pub(crate) const fn artifact_access(offline: bool) -> ArtifactAccess {
    if offline {
        ArtifactAccess::Offline
    } else {
        ArtifactAccess::Online
    }
}

fn receipt_ids(args: &ArgMatches) -> Result<Vec<ReceiptId>, HostError> {
    args.get_many::<String>("receipts")
        .into_iter()
        .flatten()
        .map(|value| {
            value
                .parse::<ReceiptId>()
                .map_err(|_| HostError::InvalidInvocation("Invalid receipt ID."))
        })
        .collect()
}

/// Resolve each `[publisher/]name[@requirement]` together from the configured catalogs.
pub(crate) fn resolve(
    args: &ArgMatches,
    scope: &InstallScope,
    platform: &TargetPlatform,
    marketplace: &Marketplace<NativeFetcher<'_>>,
    access: ArtifactAccess,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ResolutionLock, HostError> {
    let requests = args
        .get_many::<String>("module")
        .into_iter()
        .flatten()
        .map(|value| module_request(value))
        .collect::<Option<Vec<_>>>()
        .filter(|requests| !requests.is_empty())
        .ok_or(HostError::InvalidInvocation(
            "Expected a module as [publisher/]name[@version].",
        ))?;
    let mode = match access {
        ArtifactAccess::Offline => SearchMode::Offline,
        ArtifactAccess::Online => SearchMode::Refresh,
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let resolution = marketplace.resolve(
        ResolutionRequest {
            scope,
            platform,
            roots: &requests,
            pins: &[],
        },
        mode,
        now,
    )?;
    note_skipped(output, resolution.skipped())?;
    Ok(resolution.into_lock())
}

fn module_request(value: &str) -> Option<ModuleRequest> {
    let (id, version) = value.split_once('@').unwrap_or((value, "*"));
    let (publisher, name) = match id.split_once('/') {
        Some((publisher, name)) => (Some(PublisherId::try_new(publisher).ok()?), name),
        None => (None, id),
    };
    Some(ModuleRequest {
        name: ModuleName::try_new(name).ok()?,
        publisher,
        version: VersionReq::parse(version).ok()?,
        source: None,
    })
}

/// Present an install and record trust for the artifacts it newly covers.
#[implements("FR-115-AC-2", "FR-133-AC-1")]
#[implements("FR-202-AC-1", "FR-202-AC-3", "FR-202-AC-4")]
pub(crate) fn confirm_install(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    plan: &InstallPlan,
    store: &AuthorityStore,
    heading: &str,
    preapproved: Option<&ApprovedRelease>,
) -> Result<InstallApproval, HostError> {
    plan.check_rollback()?;
    store.check_approval()?;
    let mut needs_trust = false;
    let mut uses_catalog = false;
    let mut report = format!(
        "{heading}Install in {} at generation {}{}.",
        scope_directory(plan.scope()).display(),
        plan.scope().generation(),
        if plan.activates() {
            " and activate"
        } else {
            " without activation"
        }
    );
    {
        let current = store.read()?;
        for request in plan.requests() {
            uses_catalog |= matches!(request.origin, ArtifactOrigin::Catalog);
            let trust = match plan.authorization(current.as_ref(), request) {
                Ok(_) => "already trusted",
                Err(error) if error.code() == LifecycleCode::TrustDenied => {
                    needs_trust = true;
                    "newly trusted by this approval"
                }
                Err(error) => return Err(error.into()),
            };
            let origin = match request.origin {
                ArtifactOrigin::Catalog => {
                    let fingerprint = plan
                        .registration_fingerprint(&request.identity.module)
                        .ok_or_else(|| {
                            LifecycleError::new(
                                LifecycleCode::ReleaseMetadataUnavailable,
                                "The exact source registration is unavailable.",
                            )
                        })?;
                    format!(
                        "catalog {} (registration {fingerprint})",
                        request.identity.source
                    )
                }
                ArtifactOrigin::Link { directory } => directory.display().to_string(),
            };
            let party = plan.party(request.identity);
            let attribution = party.attribution(plan.review(&request.identity.module));
            if party == ix_marketplace::ModuleOrigin::Community
                && request.identity.module.publisher() == ix_marketplace::OFFICIAL_PUBLISHER
            {
                let _ = write!(
                    report,
                    " {} is not an Agent IX source.",
                    request.identity.source
                );
            }
            let _ = write!(
                report,
                " {} {} from {origin} ({}, {}, {attribution}) is {trust}.",
                request.identity.module,
                request.identity.version,
                request.identity.platform.as_str(),
                request.identity.digest.as_str(),
            );
            describe_grants(&mut report, plan, &request.identity.module);
        }
    }
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    for (name, found) in standalone_commands(plan.lock(), &search_path) {
        let _ = write!(
            report,
            " {name} is already installed at {} and is left unchanged.",
            found.display()
        );
    }
    let approved = if !uses_catalog
        && plan.assignments().is_empty()
        && preapproved.is_some_and(|release| release.covers(plan.lock()))
    {
        output
            .terminal
            .diagnostic(Record::warning("module_install_preapproved", &report))
            .map_err(HostError::OutputWrite)?;
        true
    } else {
        approve(
            output,
            "module_install_plan",
            &report,
            "Install and trust the listed artifacts?",
        )?
    };
    let approval = plan.authorize(|_| approved)?;
    if needs_trust {
        store.trust_install(plan, &approval)?;
    }
    Ok(approval)
}

#[implements("FR-200-AC-7", "FR-201-AC-3")]
fn describe_grants(report: &mut String, plan: &InstallPlan, module: &ix_marketplace::ModuleId) {
    for assignment in plan
        .assignments()
        .iter()
        .filter(|item| &item.module == module)
    {
        let names: Vec<_> = assignment
            .environment
            .iter()
            .map(ix_marketplace::VariablePattern::as_str)
            .collect();
        let _ = write!(
            *report,
            " {} at {} receives additional variables: {}.",
            assignment.module,
            assignment.root,
            names.join(", ")
        );
    }
}

/// The release that the setting names. It never approves a catalog plan (FR-060).
#[implements("FR-187-AC-2")]
fn approved_release() -> Result<Option<ApprovedRelease>, HostError> {
    let Some(value) = std::env::var_os(APPROVED_RELEASE_VARIABLE) else {
        return Ok(None);
    };
    let value = value.to_str().ok_or(HostError::InvalidInvocation(
        "IX_APPROVED_RELEASE must be publisher/name@version.",
    ))?;
    Ok(Some(value.parse()?))
}

/// Planned command roots that `PATH` already provides outside `ix`.
#[implements("FR-187-AC-4")]
fn standalone_commands(lock: &ResolutionLock, search_path: &OsStr) -> Vec<(String, PathBuf)> {
    lock.artifacts()
        .iter()
        .flat_map(LockedArtifact::contributions)
        .filter(|declaration| declaration.key.kind == ContributionKind::Command)
        .filter_map(|declaration| {
            let name = declaration.key.name.to_string();
            std::env::split_paths(search_path)
                .map(|directory| directory.join(&name))
                .find(|candidate| candidate.is_file())
                .map(|found| (name, found))
        })
        .collect()
}

fn scope_directory(plan: &ScopePlan) -> &Path {
    let scope = plan.scope();
    scope.project_root().unwrap_or(scope.state_root())
}

/// Show one exact change and ask for the operator's decision.
#[implements("FR-115-AC-7")]
pub(crate) fn approve(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    code: &str,
    report: &str,
    question: &str,
) -> Result<bool, HostError> {
    output
        .terminal
        .diagnostic(Record::warning(code, report))
        .and_then(|()| {
            output.terminal.prompt(Prompt {
                message: question,
                hint: None,
                kind: PromptKind::Confirm(false),
            })
        })
        .map(|answer| answer == PromptAnswer::Confirmed)
        .map_err(HostError::OutputWrite)
}

pub(crate) const fn approval_required() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::ApprovalRequired,
        "The operator did not approve this change.",
    )
}

const fn inaccessible() -> LifecycleError {
    LifecycleError::new(
        LifecycleCode::StorageUnavailable,
        "The module state root is inaccessible.",
    )
}

#[implements("FR-115-AC-5")]
fn confirm_receipts(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    plan: &ReceiptPlan,
) -> Result<ReceiptApproval, HostError> {
    let (verb, code, question) = match plan.action() {
        ReceiptAction::Uninstall => (
            "Remove from",
            "module_removal_plan",
            "Remove the selected receipts?",
        ),
        ReceiptAction::Rollback => (
            "Roll back in",
            "module_rollback_plan",
            "Activate the selected receipts?",
        ),
    };
    let mut report = format!(
        "{verb} {} at generation {}.",
        scope_directory(plan.scope()).display(),
        plan.scope().generation()
    );
    for effect in plan.effects() {
        let receipt = effect.receipt;
        let _ = match (&effect.artifact, effect.ends) {
            (Some(artifact), Some(activation)) => write!(
                report,
                " {} {} (receipt {receipt}) is active and ends activation {activation}.",
                artifact.module, artifact.version
            ),
            (Some(artifact), None) => write!(
                report,
                " {} {} (receipt {receipt}) is inactive.",
                artifact.module, artifact.version
            ),
            (None, _) => write!(report, " Receipt {receipt} is already absent."),
        };
    }
    let approved = approve(output, code, &report, question)?;
    Ok(plan.authorize(|_| approved)?)
}

fn publication(
    value: &Publication,
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    if json {
        return write_json(value, stdout);
    }
    write_output(
        stdout,
        format!(
            "Module scope generation {} ({:?})\n",
            value.generation, value.phase
        )
        .as_bytes(),
    )
}

#[implements("FR-202-AC-1", "FR-202-AC-3", "FR-202-AC-4")]
fn listings(
    rows: &[ModuleListing],
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    if json {
        return write_json(&rows, stdout);
    }
    if rows.is_empty() {
        return write_output(stdout, b"No installed modules in the selected scope.\n");
    }
    let mut report = String::new();
    for row in rows {
        let activation = row.activation.map(|activation| activation.to_string());
        let status = listing_status(row.state, row.reason, activation.as_deref(), row.ineligible);
        let _ = writeln!(
            report,
            "{} {} {} {} {} {} {status} {}",
            row.artifact.module,
            row.artifact.version,
            row.artifact.source,
            row.artifact.platform.as_str(),
            row.artifact.digest.as_str(),
            row.receipt,
            row.party.attribution(row.review.as_ref())
        );
    }
    write_output(stdout, report.as_bytes())
}

fn listed_report(
    events: &AppEvents,
    result: Result<Vec<ModuleListing>, LifecycleError>,
    json: bool,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let report = events.module_report().ok_or(HostError::InvalidInvocation(
        "Module lifecycle did not emit a terminal report.",
    ))?;
    if json {
        let exit = write_json(report, stdout)?;
        return result.map(|_| exit).map_err(HostError::from);
    }
    match (report, result) {
        (ModuleReport::Listed(rows), Ok(_)) => listings(rows, false, stdout),
        (ModuleReport::Failed { .. }, Err(error)) => Err(error.into()),
        (_, Err(error)) => Err(error.into()),
        (_, Ok(_)) => Err(HostError::InvalidInvocation(
            "Module lifecycle emitted a mismatched terminal report.",
        )),
    }
}

#[implements("FR-208-AC-1", "FR-208-AC-3", "FR-208-AC-4")]
fn listing_status(
    state: ReceiptState,
    reason: Option<HistoryReason>,
    activation: Option<&str>,
    ineligible: Option<LifecycleCode>,
) -> String {
    let state = match state {
        ReceiptState::Installed => "installed",
        ReceiptState::Active => "active",
        ReceiptState::Superseded => "superseded",
        ReceiptState::Unknown => "unknown",
    };
    let reason = match reason {
        Some(HistoryReason::HistoryUnrecorded) => "history_unrecorded",
        None => "none",
    };
    let activation_label = activation.unwrap_or("none");
    let eligibility = match (activation, ineligible) {
        (None, None) => "not_applicable".to_owned(),
        (None, Some(code)) => format!("blocked_without_selection({})", code.as_str()),
        (Some(_), None) => "eligible".to_owned(),
        (Some(_), Some(code)) => format!("blocked({})", code.as_str()),
    };
    format!(
        "receipt={state} history={reason} activation={activation_label} eligibility={eligibility}"
    )
}

pub(crate) fn write_json(
    value: &impl serde::Serialize,
    stdout: &mut impl Write,
) -> Result<ExitCode, HostError> {
    let json =
        ix_cli_kit::json::encode_canonical(value, false).map_err(HostError::OutputEncoding)?;
    write_output(stdout, format!("{json}\n").as_bytes())
}

pub(crate) const fn outcome(code: LifecycleCode) -> Outcome {
    match code {
        LifecycleCode::StateInvalid
        | LifecycleCode::StorageUnavailable
        | LifecycleCode::PublicationUncertain
        | LifecycleCode::RetirementUnconfirmed
        | LifecycleCode::ArtifactMismatch => Outcome::Internal,
        _ => Outcome::Refused,
    }
}

#[cfg(test)]
#[path = "lifecycle_report_tests.rs"]
mod report_tests;
