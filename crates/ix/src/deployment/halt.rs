// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Selection, confirmation and report of a local halt (FR-161).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use ix_cli_kit::streams::Record;
use ix_cluster::{Executor, Program};
use ix_deploy::{
    DeployError, DeployEvent, HaltOutcome, HaltReport, HaltTarget, LiveOptions, LiveParts,
    LiveSession, ReleaseKey, ReleaseName, bundled_releases,
};
use ix_discovery::{
    Chart, ChartSource, DeployableRole, DiscoveryErrorCode, DiscoveryMode, Namespace,
    PublicChartSource,
};
use ix_lifecycle::EventSink;
use ix_trace_rs::implements;
use ix_ui::{Completion, FrameStatus, ListingRow, Prompt, PromptAnswer, PromptKind};

use super::catalog::{Catalog, OfflineCharts, RegistryTokens};
use super::live::{Providers, options};
use super::progress::{Console, Credentials, Events};
use super::{Inputs, Selected, Systems, explicit_repository, invalid, unavailable};
use crate::cluster::{cluster_row, has_prompt, selected_target};
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::secrets::{invocation_session, legacy_ghcr_value};

/// Releases of one halt in their order.
pub(super) struct Selection {
    pub(super) names: Vec<String>,
    pub(super) complete: bool,
    pub(super) releases: Vec<HaltTarget>,
}

#[implements("FR-161-AC-1", "FR-161-AC-2", "FR-161-AC-6")]
pub(crate) fn run(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    run_observed(systems, args, output, &mut |_| {})
}

pub(crate) fn run_observed(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<ExitCode, HostError> {
    perform(systems, args, output, events).map(|(exit, _)| exit)
}

/// Remove exactly the release keyed by name and namespace, without catalog selection.
#[implements("FR-162-AC-13")]
pub(crate) fn remove(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    remove_observed(systems, args, output, &mut |_| {})
}

pub(crate) fn remove_observed(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<ExitCode, HostError> {
    let release = args
        .get_one::<String>("release")
        .ok_or_else(|| invalid("A release name is required."))?;
    let namespace = args
        .get_one::<String>("namespace")
        .ok_or_else(|| invalid("A release namespace is required."))?;
    let key = ReleaseKey::new(
        ReleaseName::try_new(release)?,
        Namespace::try_new(namespace)?,
    );
    let options = options(NonZeroUsize::MIN)?;
    let outcome = systems.on_cluster(|executor, cluster| {
        executor.obtain(Program::Helm)?;
        let bound = cluster.deployment_context()?;
        let guard = cluster.guard_deployment(&bound)?;
        let api = systems.api(guard.context())?;
        let console = RefCell::new(Console::halt(
            output.terminal.progress(),
            "ix local release remove".to_owned(),
            [&key],
        ));
        let mut credentials = Credentials {
            console: &console,
            interactive: false,
            environment: &|_| None,
            token: &|| Ok(None),
        };
        let mut progress = Events::new(&console, Some(events));
        let removed = LiveSession::new(
            LiveParts {
                executor,
                cluster,
                guard: &guard,
                api: &*api,
                credentials: &mut credentials,
                progress: &mut progress,
                receipts: None,
                certificate_hosts: None,
                certificate_timeout: Duration::ZERO,
            },
            options,
        )
        .remove_release(&key);
        let mut console = console.into_inner();
        console.halted(&key, removed.is_ok());
        console.finish(
            if removed.is_ok() {
                FrameStatus::Passed
            } else {
                FrameStatus::Failed
            },
            None,
        );
        Ok(removed?)
    })?;
    let message = match outcome {
        HaltOutcome::Removed => format!("Release '{}' removed successfully.", line(&key)),
        HaltOutcome::Absent => format!("Release '{}' was not found.", line(&key)),
        HaltOutcome::Failed => return Err(unavailable("The release could not be removed.").into()),
    };
    if args.get_flag("json") {
        return crate::lifecycle::write_json(
            &serde_json::json!({"status": outcome, "message": message}),
            output.stdout,
        );
    }
    write_output(output.stdout, format!("{message}\n").as_bytes())
}

/// Halt the selection and return the exit status with one row for each release.
#[implements("FR-161-AC-1", "FR-161-AC-2")]
pub(super) fn perform(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<(ExitCode, HaltReport), HostError> {
    let mut selected = Selected::named(args)?;
    let complete = selected.is_complete()?;
    if complete && selected.namespace.is_some() {
        return Err(invalid("--namespace applies only to named services.").into());
    }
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
        let tokens = RegistryTokens::new(&session, legacy_ghcr_value);
        let charts = systems.charts(&tokens)?;
        let catalog = Catalog::open(&inputs.roots)?;
        catalog_releases(&catalog, &charts, &selected, complete, output)?
    };
    let selection = Selection {
        names: selected.names,
        complete,
        releases,
    };
    if complete && !args.get_flag("yes") && !confirm(&selection, selected_target()?.name(), output)?
    {
        return Ok((ExitCode::SUCCESS, HaltReport::default()));
    }
    systems.on_cluster(|executor, cluster| {
        executor.obtain(Program::Helm)?;
        let providers = Providers {
            executor,
            cluster,
            api: &|context| systems.api(context),
            environment: &|_| None,
            token: &|| Ok(None),
            installer: None,
            interactive: false,
        };
        halt(&providers, &selection, options, output, events)
    })
}

/// Resolve the releases of source checkouts, dependents before their prerequisites.
fn source_releases(inputs: &Inputs, selected: &Selected<'_>) -> Result<Vec<HaltTarget>, HostError> {
    let plan = inputs.source_plan(selected, "selection".to_owned())?;
    Ok(plan
        .releases()
        .iter()
        .rev()
        .map(|release| HaltTarget {
            key: release.key().clone(),
            chart: release.chart_name().to_owned(),
        })
        .collect())
}

/// Resolve named or all charts to their releases and older child releases.
#[implements("FR-161-AC-1", "FR-161-AC-2", "FR-161-AC-7")]
pub(super) fn catalog_releases(
    catalog: &Catalog,
    registry: &(impl ChartSource + PublicChartSource),
    selected: &Selected<'_>,
    complete: bool,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<Vec<HaltTarget>, HostError> {
    let explicit = selected
        .names
        .iter()
        .map(|name| explicit_repository(name))
        .collect::<Result<Vec<_>, _>>()?;
    let known = if !complete && explicit.iter().all(Option::is_some) {
        Vec::new()
    } else {
        recorded(catalog, registry)?
    };
    let mut releases = Vec::new();
    if complete {
        for chart in &known {
            let namespace = &chart.metadata.namespace;
            releases.extend(chart_releases(catalog, registry, chart, namespace, output)?);
        }
        releases.sort_by_key(|release| tier(release.key.namespace()));
        return Ok(unique(releases));
    }
    for (name, repository) in selected.names.iter().zip(explicit) {
        let listed = |chart: &Chart| chart.pin.repository.name() == name;
        if repository.is_none() && known.iter().any(listed) {
            let chart = super::cataloged(&known, name)?;
            let declared = &chart.metadata.namespace;
            // An umbrella release stays in its declared namespace, as in a deployment.
            let namespace = match chart.metadata.role {
                DeployableRole::App => declared,
                DeployableRole::Service => selected.namespace.as_ref().unwrap_or(declared),
            };
            releases.extend(chart_releases(catalog, registry, chart, namespace, output)?);
        } else {
            let name = repository
                .as_ref()
                .map_or(name.as_str(), |(_, repository)| repository.name());
            // No catalog record tells the namespace of this release.
            let namespace = selected.namespace.clone().ok_or_else(|| {
                invalid(
                    "The catalog does not tell the namespace of a selected release. Add --namespace.",
                )
            })?;
            releases.push(target(name, namespace)?);
        }
    }
    Ok(unique(releases))
}

/// The recorded catalog at any age, or the registry when none is valid.
fn recorded(catalog: &Catalog, registry: &impl ChartSource) -> Result<Vec<Chart>, HostError> {
    let found = match catalog.load(&OfflineCharts, DiscoveryMode::Offline) {
        Err(error)
            if matches!(
                error.code(),
                DiscoveryErrorCode::OfflineCacheMiss | DiscoveryErrorCode::InvalidCache
            ) =>
        {
            catalog.load(registry, DiscoveryMode::CacheFirst)?
        }
        result => result?,
    };
    Ok(found.charts)
}

/// The release of one chart and, for an app, the older releases of its children.
#[implements("FR-161-AC-1")]
fn chart_releases(
    catalog: &Catalog,
    registry: &impl PublicChartSource,
    chart: &Chart,
    namespace: &Namespace,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<Vec<HaltTarget>, HostError> {
    let name = chart.pin.repository.name();
    let mut releases = vec![target(name, namespace.clone())?];
    if chart.metadata.role == DeployableRole::App {
        match children(catalog, registry, chart) {
            Ok(children) => {
                releases.extend(children.into_iter().map(|(name, chart)| HaltTarget {
                    key: ReleaseKey::new(name, namespace.clone()),
                    chart: chart.as_str().to_owned(),
                }));
            }
            Err(error) => output
                .terminal
                .diagnostic(Record::warning(
                    "halt_children_unknown",
                    &format!("Older child releases of {name} are not selected: {error}"),
                ))
                .map_err(HostError::OutputWrite)?,
        }
    }
    Ok(releases)
}

/// A release that has the name of its chart.
fn target(name: &str, namespace: Namespace) -> Result<HaltTarget, DeployError> {
    Ok(HaltTarget {
        key: ReleaseKey::new(ReleaseName::try_new(name)?, namespace),
        chart: name.to_owned(),
    })
}

/// The first selection of each release, in order.
fn unique(mut releases: Vec<HaltTarget>) -> Vec<HaltTarget> {
    let mut seen = BTreeSet::new();
    releases.retain(|release| seen.insert(release.key.clone()));
    releases
}

fn children(
    catalog: &Catalog,
    registry: &impl PublicChartSource,
    chart: &Chart,
) -> Result<BTreeMap<ReleaseName, ReleaseName>, HostError> {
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
    cluster: &str,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<bool, HostError> {
    let count = selection.releases.len();
    let names = selection
        .releases
        .iter()
        .map(|release| line(&release.key))
        .collect::<Vec<_>>();
    let rows = std::iter::once(cluster_row(cluster))
        .chain(names.iter().map(|name| ListingRow::Item(name, None)))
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
    let question = confirmation_question(count, cluster);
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

pub(super) fn confirmation_question(count: usize, cluster: &str) -> String {
    format!(
        "Halt all {count} listed release(s) of cluster '{cluster}'? This will uninstall every deployable and delete all PVCs in their namespaces, whoever created them."
    )
}

/// Remove the selected releases under one guard and report each of them.
#[implements("FR-161-AC-1", "FR-161-AC-4", "FR-161-AC-5")]
pub(super) fn halt<E: Executor + Sync>(
    providers: &Providers<'_, '_, E>,
    selection: &Selection,
    options: LiveOptions,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<(ExitCode, HaltReport), HostError> {
    let (executor, cluster) = (providers.executor, providers.cluster);
    let bound = cluster.deployment_context()?;
    let guard = cluster.guard_deployment(&bound)?;
    let api = (providers.api)(guard.context())?;
    let console = RefCell::new(Console::halt(
        output.terminal.progress(),
        title(selection),
        selection.releases.iter().map(|release| &release.key),
    ));
    let result = {
        let mut credentials = Credentials {
            console: &console,
            interactive: providers.interactive,
            environment: providers.environment,
            token: providers.token,
        };
        let mut progress = Events::new(&console, Some(events));
        LiveSession::new(
            LiveParts {
                executor,
                cluster,
                guard: &guard,
                api: &*api,
                credentials: &mut credentials,
                progress: &mut progress,
                receipts: None,
                certificate_hosts: None,
                certificate_timeout: Duration::ZERO,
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
    show(selection, cluster.target().name(), &report, output)?;
    let exit = if report.succeeded() {
        ExitCode::SUCCESS
    } else if executor.check_cancelled().is_err() {
        ExitCode::from(130)
    } else {
        ExitCode::from(1)
    };
    Ok((exit, report))
}

#[implements("FR-161-AC-1", "FR-161-AC-4")]
#[implements("FR-210-AC-3", "FR-065-AC-5")]
fn show(
    selection: &Selection,
    cluster: &str,
    report: &HaltReport,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let mut lines = Vec::new();
    let mut notes = Vec::new();
    for row in &report.releases {
        let result = match row.outcome {
            HaltOutcome::Removed => format!("removed, release {}", row.state),
            // The outcome of a release that was not there is its state.
            HaltOutcome::Absent => row.state.to_string(),
            HaltOutcome::Failed => format!(
                "failed, release {}: {}",
                row.state,
                row.message.as_deref().unwrap_or("no cause was reported")
            ),
        };
        lines.push((line(&row.key), result));
        notes.extend(row.kept.iter().map(|object| {
            format!(
                "Kept {} {}. It has another owner or the policy keep.",
                object.kind(),
                object.qualified_name()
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
    let rows = std::iter::once(cluster_row(cluster))
        .chain(
            lines
                .iter()
                .map(|(name, result)| ListingRow::Item(name, Some(result))),
        )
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
        (FrameStatus::Passed, Completion::Success(&summary))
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
