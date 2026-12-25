// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Selection, confirmation and report of a local halt (FR-161).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Write;
use std::process::ExitCode;

use clap::ArgMatches;
use ix_cli_kit::streams::Record;
use ix_cluster::Executor;
use ix_deploy::{
    DeployError, HaltOutcome, HaltReport, LiveOptions, LiveParts, LiveSession, ReleaseKey,
    ReleaseName, bundled_releases,
};
use ix_discovery::{
    AuthorizedCharts, Chart, ChartSource, DeployableRole, DiscoveryErrorCode, DiscoveryMode, Ghcr,
    Namespace, PublicChartSource,
};
use ix_trace_rs::implements;
use ix_ui::{Completion, FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind};

use super::catalog::{Catalog, OfflineCharts, RegistryTokens};
use super::live::{Providers, open_api, options};
use super::progress::{Console, Credentials, Events};
use super::{Inputs, Selected, connect, invalid, unavailable};
use crate::cluster::has_prompt;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::secrets::{invocation_session, legacy_ghcr_value};

/// Releases of one halt in their order.
pub(super) struct Selection {
    pub(super) names: Vec<String>,
    pub(super) complete: bool,
    pub(super) releases: Vec<ReleaseKey>,
}

#[implements("FR-161-AC-1", "FR-161-AC-2", "FR-161-AC-6")]
pub(crate) fn run(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let mut selected = Selected::named(args);
    let complete = selected.is_complete()?;
    if complete && selected.from_source {
        return Err(unavailable("A source halt requires explicitly named checkouts.").into());
    }
    let interactive = has_prompt(args) && output.terminal.interactive();
    if complete && !args.get_flag("yes") && !interactive {
        return Err(unavailable("A complete halt requires a terminal or explicit --yes.").into());
    }
    if complete {
        selected.names = vec!["all".to_owned()];
    }
    let inputs = Inputs::resolve(args)?;
    let options = options(inputs.watchers)?;
    let releases = if selected.from_source {
        source_releases(&inputs, &selected)?
    } else {
        let session = invocation_session(args)?;
        let tokens = RegistryTokens {
            session: &session,
            compatible: legacy_ghcr_value,
        };
        let charts = AuthorizedCharts::new(Ghcr::new(&tokens)?);
        let catalog = Catalog::open(&inputs.roots)?;
        catalog_releases(&catalog, &charts, &selected.names, complete, output)?
    };
    let selection = Selection {
        names: selected.names,
        complete,
        releases,
    };
    if complete && !args.get_flag("yes") && !confirm(&selection, output)? {
        return Ok(ExitCode::SUCCESS);
    }
    connect(|executor, cluster| {
        let providers = Providers {
            executor,
            cluster,
            api: &open_api,
            environment: &|_| None,
            token: &|| Ok(None),
            interactive: false,
        };
        halt(&providers, &selection, options, output)
    })
}

/// Resolve the releases of source checkouts, dependents before their prerequisites.
fn source_releases(inputs: &Inputs, selected: &Selected<'_>) -> Result<Vec<ReleaseKey>, HostError> {
    let plan = inputs.source_plan(selected, "selection".to_owned())?;
    Ok(plan
        .releases()
        .iter()
        .rev()
        .map(|release| release.key().clone())
        .collect())
}

/// Resolve named or all cataloged charts to their releases and older child releases.
#[implements("FR-161-AC-1", "FR-161-AC-2")]
pub(super) fn catalog_releases(
    catalog: &Catalog,
    registry: &(impl ChartSource + PublicChartSource),
    names: &[String],
    complete: bool,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<Vec<ReleaseKey>, HostError> {
    let known = match catalog.load(&OfflineCharts, DiscoveryMode::Offline) {
        Err(error)
            if matches!(
                error.code(),
                DiscoveryErrorCode::OfflineCacheMiss | DiscoveryErrorCode::InvalidCache
            ) =>
        {
            catalog.load(registry, DiscoveryMode::CacheFirst)?
        }
        result => result?,
    }
    .charts;
    let charts = if complete {
        known.iter().collect()
    } else {
        names
            .iter()
            .map(|name| super::cataloged(&known, name))
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut seen = BTreeSet::new();
    let mut releases = Vec::new();
    for chart in charts {
        let namespace = &chart.metadata.namespace;
        let mut names = vec![ReleaseName::try_new(chart.pin.repository.name())?];
        if chart.metadata.role == DeployableRole::App {
            match children(catalog, registry, chart) {
                Ok(children) => names.extend(children),
                Err(error) => output
                    .terminal
                    .diagnostic(Record::warning(
                        "halt_children_unknown",
                        &format!(
                            "Older child releases of {} are not selected: {error}",
                            chart.pin.repository.name()
                        ),
                    ))
                    .map_err(HostError::OutputWrite)?,
            }
        }
        for name in names {
            let key = ReleaseKey::new(name, namespace.clone());
            if seen.insert(key.clone()) {
                releases.push(key);
            }
        }
    }
    if complete {
        releases.sort_by_key(|release| tier(release.namespace()));
    }
    Ok(releases)
}

fn children(
    catalog: &Catalog,
    registry: &impl PublicChartSource,
    chart: &Chart,
) -> Result<Vec<ReleaseName>, HostError> {
    let stored = catalog
        .packages
        .package(Some(registry), chart.pin.clone())?;
    Ok(bundled_releases(&stored.package)?)
}

/// Stop applications before the identity, platform and system releases that they use.
fn tier(namespace: &Namespace) -> u8 {
    match namespace.as_str() {
        "apps" => 0,
        "auth" => 1,
        "platform" => 2,
        "system" => 3,
        _ => 4,
    }
}

fn title(selection: &Selection) -> String {
    format!("ix local halt · {}", selection.names.join(", "))
}

fn line(release: &ReleaseKey) -> String {
    format!("{}/{}", release.namespace(), release.name().as_str())
}

/// Show the complete selection and ask once.
#[implements("FR-161-AC-2")]
pub(super) fn confirm(
    selection: &Selection,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<bool, HostError> {
    let count = selection.releases.len();
    let names = selection.releases.iter().map(line).collect::<Vec<_>>();
    let rows = names
        .iter()
        .map(|name| ListingRow::Item(name, None))
        .collect::<Vec<_>>();
    let summary = format!("{count} release(s) will be uninstalled.");
    let listing = output.renderer.listing(
        &title(selection),
        FrameStatus::Passed,
        &[],
        &rows,
        Some(Completion::Success(&summary)),
    );
    write_output(output.stdout, listing.as_bytes())?;
    let question = format!(
        "Halt all {count} listed release(s)? This will uninstall every deployable and delete all PVCs in their namespaces."
    );
    let answer = output
        .terminal
        .prompt(Prompt {
            message: &question,
            hint: None,
            kind: PromptKind::Confirm(false),
        })
        .map_err(|_| unavailable("Could not read the halt confirmation."))?;
    if answer == PromptAnswer::Confirmed {
        return Ok(true);
    }
    let message = "Cancelled. No releases uninstalled.";
    output
        .terminal
        .diagnostic(Record::warning("halt_cancelled", message))
        .map_err(HostError::OutputWrite)?;
    Ok(false)
}

/// Remove the selected releases under one guard and report each of them.
#[implements("FR-161-AC-1", "FR-161-AC-4", "FR-161-AC-5")]
pub(super) fn halt<E: Executor + Sync>(
    providers: &Providers<'_, '_, E>,
    selection: &Selection,
    options: LiveOptions,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let (executor, cluster) = (providers.executor, providers.cluster);
    let bound = cluster.deployment_context()?;
    let guard = cluster.guard_deployment(&bound)?;
    let api = (providers.api)(guard.context())?;
    let console = RefCell::new(Console::halt(
        output.terminal.progress(),
        title(selection),
        &selection.releases,
    ));
    let result = {
        let mut credentials = Credentials {
            console: &console,
            interactive: providers.interactive,
            environment: providers.environment,
            token: providers.token,
        };
        let mut progress = Events(&console);
        LiveSession::new(
            LiveParts {
                executor,
                cluster,
                guard: &guard,
                api: &*api,
                credentials: &mut credentials,
                progress: &mut progress,
            },
            options,
        )
        .halt(&selection.releases, selection.complete)
    };
    let mut console = console.into_inner();
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            console.finish(FrameStatus::Failed, None);
            return Err(DeployError::into(error));
        }
    };
    for row in &report.releases {
        console.halted(&row.key, row.outcome != HaltOutcome::Failed);
    }
    let status = if report.succeeded() {
        FrameStatus::Passed
    } else {
        FrameStatus::Failed
    };
    console.finish(status, None);
    show(selection, &report, output)?;
    Ok(if report.succeeded() {
        ExitCode::SUCCESS
    } else if executor.check_cancelled().is_err() {
        ExitCode::from(130)
    } else {
        ExitCode::from(1)
    })
}

#[implements("FR-161-AC-1", "FR-161-AC-4")]
fn show(
    selection: &Selection,
    report: &HaltReport,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let mut lines = Vec::new();
    let mut notes = Vec::new();
    for row in &report.releases {
        let state = match row.outcome {
            HaltOutcome::Removed => "removed".to_owned(),
            HaltOutcome::Absent => "absent".to_owned(),
            HaltOutcome::Failed => format!(
                "failed: {}",
                row.message.as_deref().unwrap_or("the state is not known")
            ),
        };
        lines.push((line(&row.key), state));
        notes.extend(row.kept.iter().map(|object| {
            format!(
                "Kept {} {}/{}, which belongs to another owner.",
                object.kind(),
                object.namespace(),
                object.name()
            )
        }));
    }
    if !report.claims.is_empty() {
        notes.push(format!(
            "Deleted {} persistent volume claim(s).",
            report.claims.len()
        ));
    }
    if !report.volumes.is_empty() {
        notes.push(format!(
            "Cleared claimRef on {} Released PV(s).",
            report.volumes.len()
        ));
    }
    let rows = lines
        .iter()
        .map(|(name, state)| ListingRow::Item(name, Some(state)))
        .chain(notes.iter().map(|note| ListingRow::Note(note)))
        .collect::<Vec<_>>();
    let failed = report
        .releases
        .iter()
        .filter(|row| row.outcome == HaltOutcome::Failed)
        .count();
    let summary = match (failed, &report.cleanup) {
        (0, None) => format!("Halted {} release(s).", report.releases.len()),
        (0, Some(error)) => format!("The volume cleanup did not finish: {error}"),
        (failed, _) => format!("{failed} release(s) could not be halted."),
    };
    let (status, completion) = if report.succeeded() {
        (FrameStatus::Passed, Completion::Success(&*summary))
    } else {
        (
            FrameStatus::Failed,
            Completion::Diagnostic(Record::error("halt_incomplete", &summary)),
        )
    };
    let text = output
        .renderer
        .listing(&title(selection), status, &[], &rows, Some(completion));
    write_output(output.stdout, text.as_bytes())
}

/// Refuse a selection that mixes a complete halt or deployment with names.
pub(super) fn mixed() -> DeployError {
    invalid(
        "Cannot mix \"all\" with named services. Use \"all\" alone or list individual services.",
    )
}
