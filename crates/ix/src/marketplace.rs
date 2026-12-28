// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native marketplace source and discovery routes (FR-072–FR-074).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::{DiagnosticFields, Record};
use ix_marketplace::{
    CatalogCredentialRef, CatalogError, CatalogErrorCode, CatalogIndex, CatalogRow, CatalogSource,
    CatalogSourceId, ContributionKind, GitRevision, HttpsEndpoint, INDEX_FILENAME,
    LocalCatalogPath, Marketplace, NativeFetcher, PublisherId, SearchMode, SearchRequest,
    SourceLocation, write_index,
};
use ix_trace_rs::implements;
use ix_ui::{Alignment, Column, Renderer};
use serde::Serialize;

use crate::config::invocation_roots;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::secrets::catalog::{CatalogCredentials, catalog_cache, configured_sources, registry};

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Add,
    List,
    Remove,
    Search,
    Refresh,
    Index,
}

impl Route {
    pub(crate) fn from_path(path: &[&str]) -> Option<Self> {
        match path {
            ["marketplace", "add"] => Some(Self::Add),
            ["marketplace", "list"] => Some(Self::List),
            ["marketplace", "remove"] => Some(Self::Remove),
            ["search"] | ["marketplace", "search"] => Some(Self::Search),
            ["marketplace", "refresh"] => Some(Self::Refresh),
            ["marketplace", "index"] => Some(Self::Index),
            _ => None,
        }
    }

    pub(crate) fn machine_result(self, args: &ArgMatches) -> bool {
        matches!(self, Self::List | Self::Search | Self::Refresh) && args.get_flag("json")
    }

    #[implements("FR-088-AC-1", "FR-089-AC-1")]
    pub(crate) fn telemetry_operation(self, args: &ArgMatches) -> ix_telemetry::Operation {
        use ix_telemetry::Operation;

        match self {
            Self::Refresh => Operation::MarketplaceRefresh,
            Self::Search if args.get_flag("refresh") => Operation::MarketplaceRefresh,
            Self::Search => Operation::MarketplaceSearch,
            Self::Add | Self::List | Self::Remove => Operation::MarketplaceSources,
            Self::Index => Operation::MarketplaceIndex,
        }
    }
}

pub(crate) struct Invocation<'a> {
    action: Action<'a>,
    args: &'a ArgMatches,
}

enum Action<'a> {
    Registry(RegistryAction<'a>),
    Index {
        input: &'a Path,
        directory: &'a Path,
    },
}

enum RegistryAction<'a> {
    Add(CatalogSource),
    List {
        json: bool,
    },
    Remove(CatalogSourceId),
    Search {
        query: Option<&'a str>,
        source: Option<CatalogSourceId>,
        mode: SearchMode,
        json: bool,
    },
}

impl<'a> Invocation<'a> {
    #[implements("FR-072-AC-4", "FR-073-AC-5", "FR-074-AC-3")]
    pub(crate) fn bind(route: Route, args: &'a ArgMatches) -> Result<Self, HostError> {
        let action = match route {
            Route::Add => RegistryAction::Add(parse_source(args)?),
            Route::List => RegistryAction::List {
                json: args.get_flag("json"),
            },
            Route::Remove => {
                RegistryAction::Remove(CatalogSourceId::try_new(required_text(args, "source")?)?)
            }
            Route::Search | Route::Refresh => {
                let refresh = matches!(route, Route::Refresh) || args.get_flag("refresh");
                let mode = match (args.get_flag("offline"), refresh) {
                    (true, true) => {
                        return Err(CatalogError::new(
                            CatalogErrorCode::OfflineRefresh,
                            "catalog refresh requires online mode",
                        )
                        .into());
                    }
                    (true, false) => SearchMode::Offline,
                    (false, true) => SearchMode::Refresh,
                    (false, false) => SearchMode::CacheFirst,
                };
                let query = if matches!(route, Route::Search) {
                    args.get_one::<String>("query").map(String::as_str)
                } else {
                    None
                };
                RegistryAction::Search {
                    query,
                    source: args
                        .get_one::<String>("source")
                        .map(|source| CatalogSourceId::try_new(source))
                        .transpose()?,
                    mode,
                    json: args.get_flag("json"),
                }
            }
            Route::Index => {
                return Ok(Self {
                    action: Action::Index {
                        input: required_path(args, "input")?,
                        directory: required_path(args, "output-dir")?,
                    },
                    args,
                });
            }
        };
        Ok(Self {
            action: Action::Registry(action),
            args,
        })
    }

    #[implements("FR-072-AC-4", "FR-073-AC-5", "FR-074-AC-3")]
    pub(crate) fn run(
        self,
        fetcher: impl FnOnce() -> NativeFetcher<'static>,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        match self.action {
            Action::Index { input, directory } => {
                let index = if self.args.get_flag("from-source-list") {
                    CatalogIndex::read_source_list(
                        CatalogSource::official()?.publisher().clone(),
                        input,
                    )?
                } else {
                    CatalogIndex::read_file(input)?
                };
                write_index(directory, &index)?;
                line(output.stdout, &format!("Generated {INDEX_FILENAME}"))
            }
            Action::Registry(action) => action.run(self.args, fetcher, output),
        }
    }
}

impl RegistryAction<'_> {
    fn run(
        self,
        args: &ArgMatches,
        fetcher: impl FnOnce() -> NativeFetcher<'static>,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        let roots = invocation_roots(args)?;
        let registry = registry(roots.user());
        match self {
            Self::Add(source) => {
                let message = format!("Added marketplace source {}", source.id());
                registry.add(source)?;
                line(output.stdout, &message)
            }
            Self::List { json } => {
                let sources = configured_sources(roots.user())?;
                if json {
                    return machine(output.stdout, &sources);
                }
                if sources.is_empty() {
                    return line(output.stdout, "No marketplace sources configured");
                }
                render_sources(output.stdout, output.renderer, &sources)
            }
            Self::Remove(source) => {
                registry.remove(&source)?;
                line(
                    output.stdout,
                    &format!("Removed marketplace source {source}"),
                )
            }
            Self::Search {
                query,
                source,
                mode,
                json,
            } => {
                let cache = catalog_cache(&roots)?;
                let credentials = CatalogCredentials::new(&roots);
                let marketplace = Marketplace::try_new(
                    configured_sources(roots.user())?,
                    cache,
                    fetcher().with_credentials(&credentials),
                )?;
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_secs());
                let result = marketplace.search(SearchRequest {
                    query,
                    source: source.as_ref(),
                    mode,
                    now,
                })?;
                note_skipped(output, &result.skipped)?;
                let has_results = !result.rows.is_empty();
                if has_results || result.failures.is_empty() {
                    if json {
                        machine(output.stdout, &result.rows)?;
                    } else {
                        render_rows(output.stdout, output.renderer, &result.rows)?;
                    }
                }
                let outcome = match result.failures.first() {
                    None => Outcome::Ok,
                    Some(_) if has_results => Outcome::Partial,
                    Some(failure) => outcome(failure.error.code()),
                };
                for failure in result.failures {
                    output
                        .terminal
                        .diagnostic(record(&failure.error, &failure.error.to_string()))
                        .map_err(HostError::OutputWrite)?;
                }
                Ok(outcome.into())
            }
        }
    }
}

/// Tell the operator which sources have no published index. This is not a failure.
#[implements("FR-186-AC-3")]
pub(crate) fn note_skipped(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    skipped: &[CatalogSourceId],
) -> Result<(), HostError> {
    for source in skipped {
        output
            .terminal
            .diagnostic(
                Record::warning(
                    "catalog_source_skipped",
                    "The catalog has no published index here yet. It was skipped.",
                )
                .with_fields(DiagnosticFields {
                    subject: Some(source.as_str()),
                    ..DiagnosticFields::default()
                }),
            )
            .map_err(HostError::OutputWrite)?;
    }
    Ok(())
}

pub(crate) fn outcome(code: CatalogErrorCode) -> Outcome {
    match code {
        CatalogErrorCode::SourceInvalid
        | CatalogErrorCode::SourceUnknown
        | CatalogErrorCode::SelectionInvalid
        | CatalogErrorCode::OfflineRefresh => Outcome::Invalid,
        CatalogErrorCode::RegistryInvalid
        | CatalogErrorCode::CacheInvalid
        | CatalogErrorCode::WriteFailed => Outcome::Internal,
        _ => Outcome::Refused,
    }
}

pub(crate) fn record<'a>(error: &'a CatalogError, message: &'a str) -> Record<'a> {
    Record::error(error.code().as_str(), message).with_fields(DiagnosticFields {
        subject: error.context().get("source").map(String::as_str),
        reason: error.context().get("reason").map(String::as_str),
        path: error.context().get("path").map(String::as_str),
        remedy: (error.code() == CatalogErrorCode::CredentialUnavailable).then_some(
            "Check the registered private source and its stored reference with `ix secrets which`.",
        ),
        ..DiagnosticFields::default()
    })
}

fn parse_source(args: &ArgMatches) -> Result<CatalogSource, HostError> {
    let name = required_text(args, "source")?;
    let kind = args.get_one::<String>("kind").map(String::as_str);
    let location = args.get_one::<String>("location").map(String::as_str);
    let publisher = args.get_one::<String>("publisher").map(String::as_str);
    let revision = args.get_one::<String>("revision").map(String::as_str);
    let credential = args.get_one::<String>("credential-ref").map(String::as_str);
    if kind.is_none()
        && location.is_none()
        && publisher.is_none()
        && revision.is_none()
        && credential.is_none()
    {
        return Ok(CatalogSource::from_repository(name)?);
    }
    let (Some(kind), Some(location), Some(publisher)) = (kind, location, publisher) else {
        return Err(HostError::InvalidInvocation(
            "Explicit catalog registration requires --kind, --location and --publisher.",
        ));
    };
    if kind != "private" && credential.is_some() {
        return Err(HostError::InvalidInvocation(
            "Only private HTTPS catalog registrations accept --credential-ref.",
        ));
    }
    let location = match (kind, revision) {
        ("private", None) => SourceLocation::Private {
            endpoint: HttpsEndpoint::try_new(location)?,
            credential: credential.map(CatalogCredentialRef::try_new).transpose()?,
        },
        ("https", None) => SourceLocation::Https {
            endpoint: HttpsEndpoint::try_new(location)?,
        },
        ("local", None) => SourceLocation::Local {
            path: LocalCatalogPath::try_new(Path::new(location))?,
        },
        ("git", Some(revision)) => SourceLocation::Git {
            repository: HttpsEndpoint::try_new(location)?,
            revision: GitRevision::try_new(revision)?,
        },
        ("git", None) => {
            return Err(HostError::InvalidInvocation(
                "Git catalog registration requires --revision.",
            ));
        }
        _ => {
            return Err(HostError::InvalidInvocation(
                "Only Git catalog registrations accept --revision.",
            ));
        }
    };
    Ok(CatalogSource::new(
        CatalogSourceId::try_new(name)?,
        PublisherId::try_new(publisher)?,
        location,
    ))
}

fn required_text<'a>(args: &'a ArgMatches, id: &str) -> Result<&'a str, HostError> {
    args.get_one::<String>(id)
        .map(String::as_str)
        .ok_or(HostError::InvalidInvocation(
            "A marketplace argument is missing.",
        ))
}

fn required_path<'a>(args: &'a ArgMatches, id: &str) -> Result<&'a Path, HostError> {
    args.get_one::<PathBuf>(id)
        .map(PathBuf::as_path)
        .ok_or(HostError::InvalidInvocation(
            "A marketplace file path is missing.",
        ))
}

fn machine(stdout: &mut impl Write, value: &impl Serialize) -> Result<ExitCode, HostError> {
    let output =
        ix_cli_kit::json::encode_canonical(value, false).map_err(HostError::OutputEncoding)?;
    line(stdout, &output)
}

fn line(stdout: &mut impl Write, message: &str) -> Result<ExitCode, HostError> {
    write_output(stdout, format!("{message}\n").as_bytes())
}

fn table<const COLUMNS: usize>(
    stdout: &mut impl Write,
    renderer: Renderer,
    headings: [&str; COLUMNS],
    rows: &[[String; COLUMNS]],
) -> Result<ExitCode, HostError> {
    let columns = headings.map(|name| Column {
        name,
        alignment: Alignment::Left,
    });
    let values: Vec<_> = rows
        .iter()
        .map(|row| row.each_ref().map(String::as_str))
        .collect();
    let values: Vec<_> = values.iter().map(<[&str; COLUMNS]>::as_slice).collect();
    write_output(stdout, renderer.table(&columns, &values).as_bytes())
}

fn render_sources(
    stdout: &mut impl Write,
    renderer: Renderer,
    sources: &[CatalogSource],
) -> Result<ExitCode, HostError> {
    let rows: Vec<_> = sources
        .iter()
        .map(|source| {
            let (kind, locator) = match source.location() {
                SourceLocation::Official { endpoint } => ("official", endpoint.as_str().to_owned()),
                SourceLocation::Private { endpoint, .. } => {
                    ("private", endpoint.as_str().to_owned())
                }
                SourceLocation::Https { endpoint } => ("https", endpoint.as_str().to_owned()),
                SourceLocation::Local { path } => ("local", path.as_path().display().to_string()),
                SourceLocation::Git {
                    repository,
                    revision,
                } => (
                    "git",
                    format!("{}@{}", repository.as_str(), revision.as_str()),
                ),
                _ => ("unrecognized", String::new()),
            };
            [
                source.id().to_string(),
                source.publisher().to_string(),
                kind.to_owned(),
                locator,
            ]
        })
        .collect();
    table(
        stdout,
        renderer,
        ["Source", "Publisher", "Kind", "Location"],
        &rows,
    )
}

pub(crate) const fn kind_name(kind: ContributionKind) -> &'static str {
    match kind {
        ContributionKind::Command => "command",
        ContributionKind::Server => "server",
        ContributionKind::Element => "element",
        ContributionKind::Profile => "profile",
        ContributionKind::Bundle => "bundle",
        _ => "unrecognized",
    }
}

#[implements("FR-202-AC-1", "FR-202-AC-3", "FR-202-AC-4")]
fn render_rows(
    stdout: &mut impl Write,
    renderer: Renderer,
    rows: &[CatalogRow],
) -> Result<ExitCode, HostError> {
    if rows.is_empty() {
        return line(stdout, "No matching marketplace modules");
    }
    let rows: Vec<_> = rows
        .iter()
        .map(|row| {
            let kinds: Vec<_> = row
                .contributions
                .iter()
                .map(|kind| kind_name(*kind))
                .collect();
            [
                row.source.to_string(),
                format!("{}/{}", row.publisher, row.name),
                row.version.to_string(),
                kinds.join(", "),
                row.party.attribution(row.review.as_ref()),
                format!("{}, {}s", row.origin.as_str(), row.age_seconds),
            ]
        })
        .collect();
    table(
        stdout,
        renderer,
        [
            "Source",
            "Module",
            "Version",
            "Contributions",
            "Review",
            "Metadata",
        ],
        &rows,
    )
}
