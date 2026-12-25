// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Element sources, listings and repository scaffolding (FR-144 to FR-148).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cli_kit::Outcome;
use ix_cli_kit::streams::{DiagnosticFields, Record};
use ix_config::ConfigRoots;
use ix_elements::{
    ContributionError, ElementCache, ElementError, ElementErrorCode, ElementTap, ElementType,
    GitHub, GitHubToken, IX_MODULE, IX_MODULE_DESCRIPTION, Organization, Project, ProjectName,
    ROOT_TAP, RepositorySteps, SelectedContribution, TapElements, TapStore, Template,
    TemplateAccess, TemplateStore, Tools, element_repository, element_selector, module_repository,
    require_vacant, scaffold,
};
use ix_marketplace::lifecycle::{
    ArtifactLimits, AuthorityStore, Installer, LifecycleCode, LifecycleError, LocalArtifacts,
};
use ix_marketplace::{
    CatalogCache, CatalogError, ContributionSearchReport, InstallScope, Marketplace,
    MetadataOrigin, NativeFetcher, SearchMode, SearchRequest,
};
use ix_trace_rs::implements;
use ix_ui::{Completion, FrameStatus, ListingRow};

use crate::config::invocation_roots;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::secrets::catalog::{CatalogCredentials, registry};
use crate::{installed, lifecycle, marketplace, routes};

const DEFAULT_ORGANIZATION: &str = "agent-ix";
const TAP_TRUST: ListingRow<'static> =
    ListingRow::Note("Templates from this tap can run code on this computer.");

pub(crate) fn run(
    route: &[&str],
    args: &ArgMatches,
    fetcher: fn() -> NativeFetcher<'static>,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let command = Elements::new(args, fetcher)?;
    match route {
        ["tap", action] => command.tap(action, output),
        ["list"] => command.list(output),
        ["init"] => command.init(output),
        ["new"] => command.create(output),
        _ => Err(HostError::UnknownCommand),
    }
}

/// One invocation bound to its selected configuration and cache roots.
struct Elements<'a> {
    args: &'a ArgMatches,
    roots: ConfigRoots,
    taps: TapStore,
    cache: ElementCache,
    tools: Tools,
    fetcher: fn() -> NativeFetcher<'static>,
}

impl<'a> Elements<'a> {
    fn new(
        args: &'a ArgMatches,
        fetcher: fn() -> NativeFetcher<'static>,
    ) -> Result<Self, HostError> {
        let roots = invocation_roots(args)?;
        Ok(Self {
            args,
            taps: TapStore::new(roots.user()),
            cache: ElementCache::new(roots.cache()),
            roots,
            tools: Tools::new(),
            fetcher,
        })
    }

    #[implements("FR-144-AC-2", "FR-144-AC-6", "FR-048-AC-6")]
    fn tap(
        &self,
        action: &str,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        match action {
            "list" => {
                let taps = self.taps.list()?;
                let rows: Vec<_> = taps
                    .iter()
                    .map(|tap| ListingRow::Item(tap, (tap == ROOT_TAP).then_some("(root)")))
                    .collect();
                let summary = format!("{} configured.", count(taps.len(), "tap"));
                listing(output, "ix elements tap list", &[], &rows, &summary)
            }
            "add" => {
                let tap: ElementTap = self.text("url")?.parse()?;
                let (rows, summary) = if self.taps.add(&tap)? {
                    self.cache.invalidate(&tap.to_string())?;
                    (&[TAP_TRUST][..], format!("Added tap {tap}."))
                } else {
                    (&[][..], format!("Tap {tap} is already configured."))
                };
                let progress = format!("Adding tap {tap}");
                listing(output, "ix elements tap add", &[&progress], rows, &summary)
            }
            "remove" => {
                let tap = self.text("url")?;
                self.taps.remove(tap)?;
                self.cache.invalidate(tap)?;
                let progress = format!("Removing tap {tap}");
                let summary = format!("Removed tap {tap}.");
                listing(
                    output,
                    "ix elements tap remove",
                    &[&progress],
                    &[],
                    &summary,
                )
            }
            _ => Err(HostError::UnknownCommand),
        }
    }

    #[implements("FR-145-AC-4", "FR-145-AC-5", "FR-010-AC-4")]
    fn list(
        &self,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        let sources = self.taps.sources()?;
        let mode = self.mode();
        let now = now();
        let github = Self::github(mode)?;
        let discovery = TapElements::new(&self.cache, &github, mode, now);
        let mut failures = Vec::new();
        let mut groups: Vec<(String, Vec<(String, String)>)> = Vec::new();
        for tap in &sources {
            match discovery.list(tap) {
                Ok(elements) if elements.is_empty() => {}
                Ok(elements) => groups.push((
                    tap.to_string(),
                    elements
                        .iter()
                        .map(|element| {
                            (
                                element.element_type().to_owned(),
                                element.description().to_owned(),
                            )
                        })
                        .collect(),
                )),
                Err(error) => failures.push(error),
            }
        }
        let tap_elements = !groups.is_empty();
        groups.push((
            "Built-in".to_owned(),
            vec![(IX_MODULE.to_owned(), IX_MODULE_DESCRIPTION.to_owned())],
        ));
        let catalog = self.offers(mode, now);
        if let Ok(report) = &catalog {
            for offer in report.offers() {
                let title = format!("{} (marketplace)", offer.source);
                let origin = match offer.origin {
                    MetadataOrigin::Fetched => "fetched",
                    MetadataOrigin::Cached => "cached",
                };
                let item = (
                    format!("{}:{}", offer.contribution.module, offer.contribution.name),
                    format!("{} ({origin}, {}s)", offer.version, offer.age_seconds),
                );
                match groups.last_mut() {
                    Some((last, items)) if *last == title => items.push(item),
                    _ => groups.push((title, vec![item])),
                }
            }
        }

        let mut rows = Vec::new();
        for (title, items) in &groups {
            rows.push(ListingRow::Group(title));
            rows.extend(items.iter().map(|(name, description)| {
                ListingRow::Item(name, (!description.is_empty()).then_some(description))
            }));
        }
        let total = groups.iter().map(|(_, items)| items.len()).sum();
        let summary = format!("{} available.", count(total, "element"));
        if !tap_elements {
            rows.push(ListingRow::Note(
                "No tap elements found. Add a tap with `ix elements tap add <github-url>`.",
            ));
        }
        listing(output, "ix elements list", &[], &rows, &summary)?;
        let unavailable: Vec<_> = match &catalog {
            Ok(report) => report
                .failures()
                .iter()
                .map(|failure| &failure.error)
                .collect(),
            Err(error) => vec![error],
        };
        for error in &failures {
            output
                .terminal
                .diagnostic(record(error, &error.to_string()))
                .map_err(HostError::OutputWrite)?;
        }
        for error in &unavailable {
            output
                .terminal
                .diagnostic(marketplace::record(error, &error.to_string()))
                .map_err(HostError::OutputWrite)?;
        }
        Ok(if failures.is_empty() && unavailable.is_empty() {
            Outcome::Ok
        } else {
            Outcome::Partial
        }
        .into())
    }

    #[implements("FR-145-AC-6", "FR-083-AC-1", "FR-083-AC-2")]
    fn offers(
        &self,
        mode: SearchMode,
        now: Duration,
    ) -> Result<ContributionSearchReport, CatalogError> {
        let sources = registry(self.roots.user()).list()?;
        let cache = CatalogCache::new(self.roots.cache().join("marketplace"));
        let credentials = CatalogCredentials::new(&self.roots);
        let fetcher = (self.fetcher)().with_credentials(&credentials);
        Marketplace::try_new(sources, cache, fetcher)?.search_elements(SearchRequest {
            query: None,
            source: None,
            mode,
            now: now.as_secs(),
        })
    }

    #[implements("FR-146-AC-1", "FR-147-AC-2", "FR-148-AC-1")]
    fn init(
        &self,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        let element_type = self.text("type")?;
        let project = self.project(self.text("name")?.parse()?)?;
        let marketplace = element_type.contains('/');
        if self.args.get_flag("project") && !marketplace {
            return Err(HostError::InvalidInvocation(
                "`--project` applies only to a marketplace element.",
            ));
        }
        let path = if marketplace {
            self.init_contribution(element_type, &project)?
        } else {
            // An occupied destination needs no template.
            require_vacant(&project.output.join(project.name.slug()))?;
            let template = if element_type == IX_MODULE {
                Template::BuiltIn(module_repository(
                    &project.name,
                    &project.organization,
                    env!("CARGO_PKG_VERSION"),
                    &routes::reserved_roots(),
                )?)
            } else {
                self.tap_template(element_type)?
            };
            scaffold(&project, &template, &self.tools)?
        };
        let name = project.name.as_str();
        created(
            output,
            &format!("ix elements init {element_type} {name}"),
            &format!("Scaffolding {element_type} project"),
            &path,
            None,
        )
    }

    fn tap_template(&self, element_type: &str) -> Result<Template, ElementError> {
        let mode = self.mode();
        let github = Self::github(mode)?;
        let element = TapElements::new(&self.cache, &github, mode, now())
            .find(&self.taps.sources()?, element_type)?;
        Ok(Template::Repository {
            element_type: element_type.to_owned(),
            checkout: TemplateStore::new(self.roots.cache(), &self.tools)
                .select(&element, self.access())?,
        })
    }

    #[implements("FR-146-AC-4")]
    fn init_contribution(&self, selector: &str, project: &Project) -> Result<PathBuf, HostError> {
        let contribution = element_selector(selector)?;
        require_vacant(&project.output.join(project.name.slug()))?;
        let state = self.roots.user();
        let directory = lifecycle::project_directory(self.args, &self.roots)?;
        if !state.is_dir() {
            return Err(LifecycleError::new(
                LifecycleCode::ReceiptMissing,
                "The module is not installed in the selected scope.",
            )
            .into());
        }
        let scope = match directory {
            Some(directory) => InstallScope::project(state, directory),
            None => InstallScope::user(state),
        }?;
        let artifacts = LocalArtifacts::new(&[]);
        let authority = AuthorityStore::new(&scope);
        let admission = installed::admission()?;
        let reservations = routes::reserved_roots();
        let installer = Installer::new(
            scope,
            &artifacts,
            &authority,
            Some(&admission),
            &reservations,
            ArtifactLimits::default(),
        )?;
        let selected = SelectedContribution::select(&installer, &contribution)?;
        let template = Template::Repository {
            element_type: selected.element().name.clone(),
            checkout: TemplateStore::new(self.roots.cache(), &self.tools)
                .checkout(selected.element(), self.access())?,
        };
        Ok(selected.scaffold(&installer, project, &template, &self.tools)?)
    }

    #[implements("FR-148-AC-3", "FR-148-AC-4")]
    fn create(
        &self,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<ExitCode, HostError> {
        let element: ElementType = self.text("name")?.parse()?;
        let project = self.project(element.as_str().parse()?)?;
        let taps = self.taps.list()?;
        let repository = element_repository(&element, &project.organization);
        let tap = format!("github.com/{}", project.organization);
        let source = format!("{tap}/{}", repository.directory());
        let configured = taps
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(&tap) || entry.eq_ignore_ascii_case(&source));
        let path = scaffold(&project, &Template::BuiltIn(repository), &self.tools)?;
        let advice =
            (!configured).then(|| format!("Add its tap with `ix elements tap add {tap}`."));
        created(
            output,
            &format!("ix elements new {}", element.as_str()),
            &format!("Creating element {}", element.as_str()),
            &path,
            advice.as_deref(),
        )
    }

    fn project(&self, name: ProjectName) -> Result<Project, HostError> {
        let output = match self.args.get_one::<String>("output-dir") {
            Some(directory) => PathBuf::from(directory),
            None => std::env::current_dir().map_err(|_| {
                HostError::InvalidInvocation("The working directory is unavailable.")
            })?,
        };
        let organization: Organization = self
            .args
            .get_one::<String>("org")
            .map_or(DEFAULT_ORGANIZATION, String::as_str)
            .parse()?;
        let steps = if self.args.get_flag("no-git") {
            RepositorySteps::None
        } else if self.args.get_flag("no-github") {
            RepositorySteps::Commit
        } else {
            RepositorySteps::Remote
        };
        Ok(Project {
            name,
            organization,
            output,
            steps,
        })
    }

    fn mode(&self) -> SearchMode {
        if self.args.get_flag("offline") {
            SearchMode::Offline
        } else if self.args.get_flag("refresh") {
            SearchMode::Refresh
        } else {
            SearchMode::CacheFirst
        }
    }

    fn access(&self) -> TemplateAccess {
        if self.args.get_flag("offline") {
            TemplateAccess::Offline
        } else {
            TemplateAccess::Online
        }
    }

    fn github(mode: SearchMode) -> Result<GitHub, ElementError> {
        let token = if mode == SearchMode::Offline {
            None
        } else {
            GitHubToken::from_environment(|name| std::env::var_os(name))?
        };
        Ok(GitHub::new(token))
    }

    fn text(&self, name: &str) -> Result<&'a str, HostError> {
        self.args
            .get_one::<String>(name)
            .map(String::as_str)
            .ok_or(HostError::InvalidInvocation(
                "An elements argument is missing.",
            ))
    }
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn count(number: usize, noun: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {noun}{plural}")
}

fn created(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    title: &str,
    progress: &str,
    path: &Path,
    advice: Option<&str>,
) -> Result<ExitCode, HostError> {
    let rows: Vec<_> = advice.map(ListingRow::Note).into_iter().collect();
    let summary = format!("Created {}.", path.display());
    listing(output, title, &[progress], &rows, &summary)
}

fn listing(
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    title: &str,
    progress: &[&str],
    rows: &[ListingRow<'_>],
    summary: &str,
) -> Result<ExitCode, HostError> {
    let report = output.renderer.listing(
        title,
        FrameStatus::Passed,
        progress,
        rows,
        Some(Completion::Success(summary)),
    );
    write_output(output.stdout, report.as_bytes())
}

pub(crate) const fn outcome(code: ElementErrorCode) -> Outcome {
    match code {
        ElementErrorCode::TapInvalid
        | ElementErrorCode::TapsInvalid
        | ElementErrorCode::NameInvalid => Outcome::Invalid,
        ElementErrorCode::StorageFailed | ElementErrorCode::PublishFailed => Outcome::Internal,
        // The project exists and a later step is missing.
        ElementErrorCode::RepositoryFailed => Outcome::Partial,
        _ => Outcome::Refused,
    }
}

pub(crate) fn record<'a>(error: &'a ElementError, message: &'a str) -> Record<'a> {
    let context = |key| error.context().get(key).map(String::as_str);
    let remedy = match error.code() {
        ElementErrorCode::OfflineMissing => Some("Run the command without `--offline`."),
        ElementErrorCode::ElementUnknown => Some("ix elements list"),
        ElementErrorCode::DestinationOccupied => {
            Some("Continue in the existing directory, or choose another name or `--output-dir`.")
        }
        ElementErrorCode::RepositoryFailed => {
            Some("Finish the step in the project directory. The project is kept.")
        }
        _ => None,
    };
    Record::error(error.code().as_str(), message).with_fields(DiagnosticFields {
        reason: context("step"),
        path: context("path"),
        subject: context("tap")
            .or_else(|| context("repository"))
            .or_else(|| context("tool")),
        remedy,
        ..DiagnosticFields::default()
    })
}

impl From<ContributionError> for HostError {
    fn from(error: ContributionError) -> Self {
        match error {
            ContributionError::Element(error) => error.into(),
            ContributionError::Lifecycle(error) => error.into(),
        }
    }
}
