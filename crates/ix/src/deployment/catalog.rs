// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Chart catalog, registry credential and inventory routes (FR-091 and FR-162).

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::Record;
use ix_config::ConfigRoots;
use ix_discovery::{
    Chart, ChartCache, ChartChange, ChartDiscovery, ChartPackages, ChartSource, DeployableRole,
    DiscoveryError, DiscoveryErrorCode, DiscoveryMode, GhcrOrganization, RegistryCredential,
    RegistryCredentialLookup,
};
use ix_marketplace::SearchMode;
use ix_secrets::{Keyring, SecretValue, SecretsError, Session};
use ix_trace_rs::implements;
use ix_ui::{Alignment, Column, Completion, FrameStatus, ListingRow, Renderer, Table};
use serde::Serialize;

use super::servers::{self, ServerRow};
use super::{Systems, invalid, unavailable};
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::marketplace;
use crate::secrets::{GHCR, invocation_session, legacy_ghcr_value};
use crate::terminal::Terminal;

const UNCATEGORIZED: &str = "uncategorized";

/// Registry token of one invocation, looked up only when an operation needs it.
pub(super) struct RegistryTokens<'a, K, E> {
    session: &'a Session<K, E>,
    /// Compatible variables that rank below `IX_GHCR_TOKEN` and above the stored token.
    compatible: fn() -> Result<Option<SecretValue>, SecretsError>,
    /// Token that this invocation fixed for all of its reads.
    bound: OnceCell<SecretValue>,
}

impl<'a, K: Keyring, E: Fn(&str) -> Option<OsString>> RegistryTokens<'a, K, E> {
    pub(super) const fn new(
        session: &'a Session<K, E>,
        compatible: fn() -> Result<Option<SecretValue>, SecretsError>,
    ) -> Self {
        Self {
            session,
            compatible,
            bound: OnceCell::new(),
        }
    }

    /// Credential session that stores a replacement token.
    pub(super) const fn session(&self) -> &'a Session<K, E> {
        self.session
    }

    /// Fix the token of this invocation. The first binding stays.
    #[implements("FR-054-AC-6")]
    pub(super) fn bind(&self, value: SecretValue) {
        let _ = self.bound.set(value);
    }

    #[implements("FR-162-AC-7", "FR-054-AC-6")]
    pub(super) fn token(&self) -> Result<Option<SecretValue>, SecretsError> {
        if let Some(value) = self.bound.get() {
            return Ok(Some(value.clone()));
        }
        let declaration = GHCR.declaration()?;
        let value = if self.session.environment_overrides(&declaration)? {
            None
        } else {
            (self.compatible)()?
        };
        let value = match value {
            Some(value) => Some(value),
            None => self
                .session
                .resolve(&declaration, None)?
                .map(|found| found.value),
        };
        Ok(value
            .filter(|value| !value.expose_secret().trim().is_empty())
            .map(|value| SecretValue::new(value.expose_secret().trim())))
    }
}

impl<K: Keyring, E: Fn(&str) -> Option<OsString>> RegistryCredentialLookup
    for RegistryTokens<'_, K, E>
{
    fn registry_credential(
        &self,
        _: &GhcrOrganization,
    ) -> Result<RegistryCredential, DiscoveryError> {
        let refuse = |message: String| {
            DiscoveryError::new(DiscoveryErrorCode::CredentialUnavailable, message)
        };
        let token = self
            .token()
            .map_err(|error| refuse(format!("The registry token cannot be read: {error}")))?
            .ok_or_else(|| {
                refuse(
                    "No registry token is available. Set IX_GHCR_TOKEN or run \
                     ix secrets set local.ghcr-token."
                        .to_owned(),
                )
            })?;
        RegistryCredential::try_new(token.expose_secret().to_owned())
    }
}

/// The local store of verified chart packages below the selected IX root.
pub(crate) fn chart_packages(roots: &ConfigRoots) -> ChartPackages {
    ChartPackages::new(roots.cache().join("deployments").join("charts"))
}

/// Chart metadata and packages of the selected organization.
pub(super) struct Catalog {
    organization: GhcrOrganization,
    cache: ChartCache,
    pub(super) packages: ChartPackages,
    now: u64,
}

impl Catalog {
    pub(super) fn open(roots: &ConfigRoots) -> Result<Self, HostError> {
        let organization = env::var("IX_ORG").unwrap_or_else(|_| "agent-ix".to_owned());
        let organization = GhcrOrganization::try_new(&organization)
            .map_err(|_| invalid("Invalid GHCR organization."))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| unavailable("The current time cannot validate a chart cache."))?
            .as_secs();
        let directory = roots.cache().join("deployments");
        Ok(Self {
            organization,
            cache: ChartCache::new(directory.join("metadata")),
            packages: chart_packages(roots),
            now,
        })
    }

    pub(super) fn load(
        &self,
        source: &impl ChartSource,
        mode: DiscoveryMode,
    ) -> Result<ChartDiscovery, DiscoveryError> {
        self.cache.load(source, &self.organization, mode, self.now)
    }
}

/// Source for reads that must not leave the local cache.
pub(super) struct OfflineCharts;

impl ChartSource for OfflineCharts {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Err(DiscoveryError::new(
            DiscoveryErrorCode::OfflineCacheMiss,
            "The operation uses cached chart metadata.",
        ))
    }
}

/// Requested catalog view.
pub(super) struct Filters<'a> {
    pub(super) role: Option<DeployableRole>,
    pub(super) category: Option<&'a str>,
    pub(super) tag: Option<&'a str>,
}

impl Filters<'_> {
    /// Whether the view has servers. An advertised server has no role, category or tag.
    const fn admits_servers(&self) -> bool {
        self.role.is_none() && self.category.is_none() && self.tag.is_none()
    }

    fn admits(&self, chart: &Chart) -> bool {
        self.role.is_none_or(|role| role == chart.metadata.role)
            && self.category.is_none_or(|name| name == category(chart))
            && self
                .tag
                .is_none_or(|tag| chart.metadata.tags.iter().any(|own| own == tag))
    }
}

fn category(chart: &Chart) -> &str {
    chart.metadata.category.as_deref().unwrap_or(UNCATEGORIZED)
}

pub(super) const fn role(role: DeployableRole) -> &'static str {
    match role {
        DeployableRole::App => "app",
        DeployableRole::Service => "service",
    }
}

#[implements(
    "FR-092-AC-4",
    "FR-162-AC-4",
    "FR-162-AC-6",
    "FR-162-AC-10",
    "FR-162-AC-14"
)]
pub(crate) fn list(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let text = |name| args.get_one::<String>(name).map(String::as_str);
    let filters = Filters {
        role: text("role").map(|name| match name {
            "app" => DeployableRole::App,
            _ => DeployableRole::Service,
        }),
        category: text("category"),
        tag: text("tag"),
    };
    let (mode, search) = if args.get_flag("refresh") {
        (DiscoveryMode::Refresh, SearchMode::Refresh)
    } else {
        (DiscoveryMode::CacheFirst, SearchMode::CacheFirst)
    };
    let found = discover(systems, args, mode)?;
    let report = filters
        .admits_servers()
        .then(|| {
            let roots = crate::config::invocation_roots(args)?;
            Ok::<_, HostError>(servers::search(systems, &roots, search)?)
        })
        .transpose()?;
    let servers = report
        .iter()
        .flat_map(ix_marketplace::ContributionSearchReport::offers)
        .map(ServerRow::from)
        .collect::<Vec<_>>();
    let shown = if args.get_flag("json") {
        let deployables = found
            .charts
            .iter()
            .filter(|chart| filters.admits(chart))
            .map(|chart| Deployable {
                name: chart.pin.repository.name(),
                version: chart.pin.version.as_str(),
                role: role(chart.metadata.role),
                tags: &chart.metadata.tags,
            })
            .collect();
        crate::lifecycle::write_json(
            &CatalogReport {
                deployables,
                servers,
            },
            output.stdout,
        )?
    } else {
        show(&found, &filters, &servers, output)?
    };
    let Some(report) = report else {
        return Ok(shown);
    };
    marketplace::note_skipped(output, report.skipped())?;
    for failure in report.failures() {
        output
            .terminal
            .diagnostic(marketplace::record(
                &failure.error,
                &failure.error.to_string(),
            ))
            .map_err(HostError::OutputWrite)?;
    }
    Ok(if report.failures().is_empty() {
        shown
    } else {
        Outcome::Partial.into()
    })
}

#[derive(Serialize)]
struct CatalogReport<'a> {
    deployables: Vec<Deployable<'a>>,
    servers: Vec<ServerRow<'a>>,
}

#[derive(Serialize)]
struct Deployable<'a> {
    name: &'a str,
    version: &'a str,
    role: &'static str,
    tags: &'a [String],
}

#[implements("FR-162-AC-5", "FR-162-AC-11")]
pub(crate) fn refresh(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let found = discover(systems, args, DiscoveryMode::Refresh)?;
    if args.get_flag("json") {
        let message = render_changes(&found, Terminal::piped().stdout);
        return crate::lifecycle::write_json(
            &RefreshReport {
                count: found.charts.len(),
                message: message.trim_end_matches(['\r', '\n']),
            },
            output.stdout,
        );
    }
    show_changes(&found, output)
}

#[derive(Serialize)]
struct RefreshReport<'a> {
    count: usize,
    message: &'a str,
}

/// Read the catalog with the registry token of this invocation.
pub(super) fn discover(
    systems: &impl Systems,
    args: &ArgMatches,
    mode: DiscoveryMode,
) -> Result<ChartDiscovery, HostError> {
    let session = invocation_session(args)?;
    let tokens = RegistryTokens::new(&session, legacy_ghcr_value);
    let source = systems.charts(&tokens)?;
    let roots = crate::config::invocation_roots(args)?;
    Ok(Catalog::open(&roots)?.load(&source, mode)?)
}

#[implements("FR-162-AC-4", "FR-162-AC-14")]
pub(super) fn show(
    found: &ChartDiscovery,
    filters: &Filters<'_>,
    servers: &[ServerRow<'_>],
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let mut groups = BTreeMap::<&str, Vec<&Chart>>::new();
    for chart in found.charts.iter().filter(|chart| filters.admits(chart)) {
        groups.entry(category(chart)).or_default().push(chart);
    }
    let mut cells = Vec::new();
    for (name, charts) in &mut groups {
        charts.sort_by(|left, right| {
            (left.pin.repository.name(), &left.pin.repository)
                .cmp(&(right.pin.repository.name(), &right.pin.repository))
        });
        cells.extend(charts.iter().map(|chart| {
            [
                (*name).to_owned(),
                chart.pin.repository.name().to_owned(),
                role(chart.metadata.role).to_owned(),
                chart.pin.version.as_str().to_owned(),
                chart.metadata.title.clone().unwrap_or_default(),
                chart.metadata.tags.join(", "),
            ]
        }));
    }
    let cells = cells
        .iter()
        .map(|row| row.each_ref().map(String::as_str))
        .collect::<Vec<_>>();
    let rows = cells.iter().map(<[_; 6]>::as_slice).collect::<Vec<_>>();
    let columns = ["CATEGORY", "NAME", "TYPE", "VERSION", "TITLE", "TAGS"].map(|name| Column {
        name,
        alignment: Alignment::Left,
    });
    let server_cells = servers.iter().map(ServerRow::cells).collect::<Vec<_>>();
    let server_cells = server_cells
        .iter()
        .map(|row| row.each_ref().map(String::as_str))
        .collect::<Vec<_>>();
    let server_rows = server_cells
        .iter()
        .map(<[_; 5]>::as_slice)
        .collect::<Vec<_>>();
    let server_columns = ["SERVER", "MODULE", "SOURCE", "VERSION", "METADATA"].map(|name| Column {
        name,
        alignment: Alignment::Left,
    });
    let mut summary = format!("{} deployable(s). {}", rows.len(), age(found));
    if !servers.is_empty() {
        let _ = write!(summary, " {} marketplace server(s).", servers.len());
    }
    let mut tables = Vec::new();
    if !rows.is_empty() {
        tables.push(Table {
            columns: &columns,
            rows: &rows,
        });
    }
    if !server_rows.is_empty() {
        tables.push(Table {
            columns: &server_columns,
            rows: &server_rows,
        });
    }
    let completion = if tables.is_empty() {
        Completion::Diagnostic(Record::warning("catalog_empty", "No deployables found."))
    } else {
        Completion::Success(&summary)
    };
    let text = output
        .renderer
        .table_report("ix local list", &tables, Some(completion));
    write_output(output.stdout, text.as_bytes())
}

fn age(found: &ChartDiscovery) -> String {
    match found.age_seconds {
        0..60 => "The catalog is current.".to_owned(),
        seconds @ 60..7_200 => format!("The catalog is {} min old.", seconds / 60),
        seconds => format!("The catalog is {} h old.", seconds / 3_600),
    }
}

#[implements("FR-162-AC-5")]
pub(super) fn show_changes(
    found: &ChartDiscovery,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let text = render_changes(found, output.renderer);
    write_output(output.stdout, text.as_bytes())
}

fn render_changes(found: &ChartDiscovery, renderer: Renderer) -> String {
    let changes = found
        .changes
        .iter()
        .map(|change| {
            let chart = &change.current;
            (
                format!(
                    "{}:{}",
                    role(chart.metadata.role),
                    chart.pin.repository.name()
                ),
                describe(change),
            )
        })
        .collect::<Vec<_>>();
    let rows = changes
        .iter()
        .map(|(name, detail)| ListingRow::Item(name, Some(detail)))
        .collect::<Vec<_>>();
    let summary = if changes.is_empty() {
        format!("Registry up to date. {} deployable(s).", found.charts.len())
    } else {
        format!("Refreshed: {} chart(s) updated.", changes.len())
    };
    renderer.listing(
        "ix local refresh",
        FrameStatus::Passed,
        &[],
        &rows,
        Some(Completion::Success(&summary)),
    )
}

fn describe(change: &ChartChange) -> String {
    let current = change.current.pin.version.as_str();
    match &change.previous {
        None => format!("(new) {current}"),
        Some(former) if former.version.as_str() == current => {
            format!("{current}, published again with other content")
        }
        Some(former) => format!("{} -> {current}", former.version.as_str()),
    }
}
