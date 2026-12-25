// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host composition for target-bound deployment planning.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cluster::{Cluster, Environment, SystemExecutor, Target};
use ix_config::{ConfigRoots, ConfigStore, LOCAL, LocalIngress};
use ix_deploy::{
    Change, DeployError, DeployErrorCode, Helm, ImageOptions, ImagePackage, ModuleServers, Plan,
    Preview, PreviewMode, ReleaseName, SourceOptions, SourceRequest, Values, plan_image,
    plan_source, read_values,
};
use ix_discovery::{
    Chart, ChartCache, ChartPackages, ChartRepository, ChartSource, ChartTag, DeployableRole,
    DiscoveryError, DiscoveryErrorCode, DiscoveryMode, Ghcr, GhcrOrganization, Namespace,
    PublicChartSource, StoredChart,
};
use ix_marketplace::lifecycle::{ArtifactLimits, AuthorityStore, Installer, LocalArtifacts};
use ix_marketplace::{ContributionKey, ContributionKind, ModuleId};
use ix_trace_rs::implements;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};

#[implements("FR-105-AC-1", "FR-106-AC-4", "FR-114-AC-1", "FR-114-AC-2")]
pub(crate) fn run(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let namespace = args
        .get_one::<String>("namespace")
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map(Namespace::try_new)
        .transpose()
        .map_err(|_| invalid("Invalid requested deployment namespace."))?;
    let names = collected(args, "services");
    let from_source = args.get_flag("from-source") || args.get_flag("src");
    let module = module_selection(args)?;
    let all = module.is_none() && (names.is_empty() || names.iter().any(|name| name == "all"));
    if all && !from_source {
        return Err(invalid(
            "Image deployment requires explicitly named releases. 'all' requires --from-source.",
        )
        .into());
    }
    if !(args.get_flag("plan") || args.get_flag("diff") || args.get_flag("dry-run")) {
        return Err(HostError::BuiltinUnavailable("local up".to_owned()));
    }
    if all {
        return Err(unavailable("Source previews require explicitly named checkouts.").into());
    }
    let inputs = Inputs::resolve(args)?;
    let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let lock_root = inputs.home.join(".cache/ix/cluster-locks");
    let docker_context = env::var_os("DOCKER_CONTEXT").filter(|value| !value.is_empty());
    let docker_host = env::var_os("DOCKER_HOST").filter(|value| !value.is_empty());
    let kubeconfig = env::var_os("KUBECONFIG").filter(|value| !value.is_empty());
    let executor = SystemExecutor::process()?;
    let cluster = Cluster::connect(
        &executor,
        target,
        Environment {
            docker_context: docker_context.as_deref(),
            docker_host: docker_host.as_deref(),
            kubeconfig: kubeconfig.as_deref(),
            lock_root: &lock_root,
        },
    )?;
    let bound = cluster.deployment_context()?;
    let plan = if let Some((module, contribution)) = module {
        inputs.module_plan(args, bound.identity(), &module, &contribution, namespace)?
    } else if from_source {
        inputs.source_plan(args, bound.identity(), &names, namespace)?
    } else {
        inputs.image_plan(args, bound.identity(), &names, namespace)?
    };
    let helm = Helm::new(&executor);
    let mode = if args.get_flag("diff") {
        PreviewMode::Diff
    } else if args.get_flag("dry-run") {
        PreviewMode::DryRun
    } else {
        PreviewMode::Plan
    };
    let plan = if mode == PreviewMode::Plan {
        plan
    } else {
        helm.resolve_dependencies(plan)?
    };
    let preview = helm.preview(bound.context(), plan, mode)?;
    if args.get_flag("expose") {
        return Err(unavailable("Tunnel exposure requires the separate tunnel provider.").into());
    }
    if args.get_flag("json") {
        let mut json = ix_cli_kit::json::encode_canonical(&preview, false)
            .map_err(HostError::OutputEncoding)?;
        json.push('\n');
        return write_output(output.stdout, json.as_bytes());
    }
    write_output(
        output.stdout,
        describe(bound.target().name(), preview).as_bytes(),
    )
}

fn describe(cluster: &str, preview: Vec<Preview>) -> String {
    use std::fmt::Write as _;
    let mut text = format!("Local cluster {cluster}\n");
    for row in preview {
        let change = match row.change {
            None => "planned",
            Some(Change::Install) => "install",
            Some(Change::Upgrade) => "upgrade",
            Some(Change::Observe) => "observe",
            Some(Change::Unchanged) => "unchanged",
            Some(Change::Indeterminate) => "indeterminate",
        };
        let _ = writeln!(
            text,
            "{change} {}/{} ({})",
            row.key.namespace(),
            row.key.name().as_str(),
            row.provenance
        );
        if let Some(path) = row.site_path {
            let _ = writeln!(text, "Site values: {}", path.display());
        }
        for prerequisite in row.prerequisites {
            let _ = writeln!(text, "Requires {prerequisite}");
        }
        for child in row.children {
            let declared = child.declared_version.as_deref().unwrap_or("unspecified");
            if let Some(advertised) = child.advertised_version {
                let _ = writeln!(
                    text,
                    "  {} ({declared}, advertised {advertised})",
                    child.name.as_str()
                );
            } else {
                let _ = writeln!(text, "  {} ({declared})", child.name.as_str());
            }
        }
    }
    text
}

/// Host configuration captured once for one invocation.
struct Inputs {
    roots: ConfigRoots,
    home: PathBuf,
    profile: String,
    settings: BTreeMap<String, String>,
    auth_audience: Option<String>,
    tags: Tags,
}

impl Inputs {
    #[implements("FR-108-AC-1", "FR-108-AC-3")]
    fn resolve(args: &ArgMatches) -> Result<Self, HostError> {
        let roots = crate::config::invocation_roots(args)?;
        let snapshot = ConfigStore::new(roots.clone(), &[LOCAL])?.snapshot(
            "local",
            &|name: &str| env::var_os(name),
            &[],
        )?;
        let ingress = LocalIngress::resolve(&snapshot, &|name: &str| env::var_os(name))?;
        let home = home::home_dir()
            .ok_or_else(|| unavailable("Could not resolve the local deployment home."))?;
        let profile = env::var("IX_PROFILE")
            .unwrap_or_else(|_| "local".to_owned())
            .to_ascii_lowercase();
        if !matches!(
            profile.as_str(),
            "local" | "demo" | "alpha" | "beta" | "prod"
        ) {
            return Err(invalid("Unknown source values profile.").into());
        }
        let auth_audience = snapshot
            .get("auth.clientAudienceAllowlist")
            .map(|value| ix_cli_kit::json::encode_canonical(value, false))
            .transpose()
            .map_err(HostError::OutputEncoding)?;
        Ok(Self {
            settings: helm_values(ingress, &home, &profile),
            tags: Tags {
                include: collected(args, "include-tag"),
                exclude: collected(args, "exclude-tag"),
            },
            roots,
            home,
            profile,
            auth_audience,
        })
    }

    fn source_plan(
        &self,
        args: &ArgMatches,
        cluster: String,
        names: &[String],
        namespace: Option<Namespace>,
    ) -> Result<Plan, HostError> {
        let names = names
            .iter()
            .map(|name| ReleaseName::try_new(name))
            .collect::<Result<Vec<_>, _>>()?;
        let development_root =
            env::var_os("IX_DEV_DIR").map_or_else(|| self.home.join("dev"), PathBuf::from);
        let configured_tag = env::var("IX_IMAGE_TAG").unwrap_or_else(|_| "latest".to_owned());
        Ok(plan_source(SourceRequest {
            cluster,
            development_root: &development_root,
            config_root: self.roots.user(),
            names: &names,
            options: SourceOptions {
                namespace,
                include_tags: &self.tags.include,
                exclude_tags: &self.tags.exclude,
                profile: &self.profile,
                image_tag: args
                    .get_one::<String>("tag")
                    .map_or(configured_tag.as_str(), String::as_str),
                settings: &self.settings,
                auth_audience: self.auth_audience.as_deref(),
                refresh: args.get_flag("refresh"),
                offline: args.get_flag("offline"),
            },
        })?)
    }

    fn image_plan(
        &self,
        args: &ArgMatches,
        cluster: String,
        names: &[String],
        namespace: Option<Namespace>,
    ) -> Result<Plan, HostError> {
        // A preview has no authority to read the operator's registry credential.
        let registry = Ghcr::anonymous()?;
        let source: Option<&dyn PublicChartSource> =
            (!args.get_flag("offline")).then_some(&registry);
        plan_images(
            &self.roots,
            source,
            cluster,
            names,
            &self.tags,
            args.get_flag("latest"),
            ImageOptions {
                namespace,
                image_tag: args.get_one::<String>("tag").map(String::as_str),
                settings: &self.settings,
                auth_audience: self.auth_audience.as_deref(),
                excluded_children: &BTreeSet::new(),
                advertised_versions: &BTreeMap::new(),
            },
        )
    }

    /// Plan the servers of an installed profile or bundle from its pinned receipts.
    #[implements("FR-171-AC-2", "FR-171-AC-3", "FR-171-AC-4")]
    fn module_plan(
        &self,
        args: &ArgMatches,
        cluster: String,
        module: &ModuleId,
        contribution: &ContributionKey,
        namespace: Option<Namespace>,
    ) -> Result<Plan, HostError> {
        let scope = crate::lifecycle::installed_scope(args, &self.roots)?;
        let artifacts = LocalArtifacts::new(&[]);
        let authority = AuthorityStore::new(&scope);
        let admission = crate::installed::admission()?;
        let reservations = crate::routes::reserved_roots();
        let installer = Installer::new(
            scope,
            &artifacts,
            &authority,
            Some(&admission),
            &reservations,
            ArtifactLimits::default(),
        )?;
        let servers = ModuleServers::select(&installer, module, contribution)?;
        let mut sites = BTreeMap::new();
        for name in servers.names() {
            if let Some(site) = site_values(&self.roots, name)? {
                sites.insert(name.clone(), site);
            }
        }
        Ok(servers.plan(
            &installer,
            cluster,
            &sites,
            &|metadata| self.tags.matches(&metadata.tags),
            &ImageOptions {
                namespace,
                image_tag: args.get_one::<String>("tag").map(String::as_str),
                settings: &self.settings,
                auth_audience: self.auth_audience.as_deref(),
                excluded_children: &BTreeSet::new(),
                advertised_versions: &BTreeMap::new(),
            },
        )?)
    }
}

/// Read the explicit profile or bundle option.
#[implements("FR-171-AC-4")]
fn module_selection(args: &ArgMatches) -> Result<Option<(ModuleId, ContributionKey)>, HostError> {
    for (option, kind) in [
        ("profile", ContributionKind::Profile),
        ("bundle", ContributionKind::Bundle),
    ] {
        if let Some(selector) = args.get_one::<String>(option) {
            return ContributionKey::qualified(kind, selector).map(Some).ok_or(
                HostError::InvalidInvocation(
                    "A profile or bundle is written as `<publisher>/<module>:<name>`.",
                ),
            );
        }
    }
    Ok(None)
}

/// Read the operator's optional values for one release.
fn site_values(
    roots: &ConfigRoots,
    name: &ReleaseName,
) -> Result<Option<(PathBuf, Values)>, DeployError> {
    let path = roots
        .user()
        .join("values.d")
        .join(format!("{}.yaml", name.as_str()));
    Ok(read_values(&path)?.map(|values| (path, values)))
}

fn collected(args: &ArgMatches, name: &str) -> Vec<String> {
    args.get_many::<String>(name)
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}

struct Tags {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Tags {
    fn matches(&self, tags: &[String]) -> bool {
        self.include.iter().all(|tag| tags.contains(tag))
            && self.exclude.iter().all(|tag| !tags.contains(tag))
    }
}

struct OfflineCharts;

impl ChartSource for OfflineCharts {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Err(DiscoveryError::new(
            DiscoveryErrorCode::OfflineCacheMiss,
            "The deployment preview uses cached chart metadata.",
        ))
    }
}

/// One image chart selection, before its bytes are read.
enum Selection<'a> {
    /// An explicit public OCI repository.
    Public(GhcrOrganization, ChartRepository),
    /// A pin from the cached organization catalog.
    Cataloged(&'a Chart),
}

fn explicit_repository(
    selected: &str,
) -> Result<Option<(GhcrOrganization, ChartRepository)>, DeployError> {
    let Some(path) = selected.strip_prefix("oci://") else {
        return Ok(None);
    };
    path.strip_prefix("ghcr.io/")
        .and_then(|path| path.split_once('/'))
        .and_then(|(organization, repository)| {
            Some((
                GhcrOrganization::try_new(organization).ok()?,
                ChartRepository::try_new(repository).ok()?,
            ))
        })
        .map(Some)
        .ok_or_else(|| {
            invalid(
                "An OCI chart selection has the form oci://ghcr.io/<organization>/<repository>.",
            )
        })
}

/// Select, acquire and plan image charts. Remote reads need `source`.
#[implements("FR-107-AC-2", "FR-107-AC-3", "FR-108-AC-2", "FR-114-AC-1")]
fn plan_images(
    roots: &ConfigRoots,
    source: Option<&dyn PublicChartSource>,
    cluster: String,
    names: &[String],
    tags: &Tags,
    latest: bool,
    options: ImageOptions<'_>,
) -> Result<Plan, HostError> {
    let organization = env::var("IX_ORG").unwrap_or_else(|_| "agent-ix".to_owned());
    let organization = GhcrOrganization::try_new(&organization)
        .map_err(|_| invalid("Invalid GHCR organization."))?;
    let explicit = names
        .iter()
        .map(|name| explicit_repository(name))
        .collect::<Result<Vec<_>, _>>()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| unavailable("The current time cannot validate a chart cache."))?
        .as_secs();
    let cache = roots.cache().join("deployments");
    let catalog = match ChartCache::new(cache.join("metadata")).load(
        &OfflineCharts,
        &organization,
        DiscoveryMode::Offline,
        now,
    ) {
        Ok(discovery) => discovery.charts,
        Err(error)
            if error.code() == DiscoveryErrorCode::OfflineCacheMiss
                && explicit.iter().all(Option::is_some) =>
        {
            Vec::new()
        }
        Err(error) => return Err(error.into()),
    };
    let mut selections = Vec::new();
    for (name, explicit) in names.iter().zip(explicit) {
        let selection = if let Some((organization, repository)) = explicit {
            Selection::Public(organization, repository)
        } else {
            let mut matching = catalog
                .iter()
                .filter(|chart| name == chart.pin.repository.name());
            let (Some(chart), None) = (matching.next(), matching.next()) else {
                return Err(invalid(
                    "An image chart selection is missing or ambiguous in the cached catalog.",
                )
                .into());
            };
            Selection::Cataloged(chart)
        };
        let release = match &selection {
            Selection::Public(_, repository) => repository.name(),
            Selection::Cataloged(chart) => chart.pin.repository.name(),
        };
        let site = site_values(roots, &ReleaseName::try_new(release)?)?;
        selections.push((selection, site));
    }
    let store = ChartPackages::new(cache.join("charts"));
    let mut stored = Vec::new();
    for (selection, site) in selections {
        let package: StoredChart = match selection {
            Selection::Public(organization, repository) => {
                store.select(source, &organization, &repository)?
            }
            Selection::Cataloged(chart) => store.package(source, chart.pin.clone())?,
        };
        let metadata = &package.chart.metadata;
        if metadata.role == DeployableRole::Service && !tags.matches(&metadata.tags) {
            return Err(invalid(
                "A selected image service does not match the requested tag filters.",
            )
            .into());
        }
        stored.push((package, site));
    }
    let packages = stored
        .iter_mut()
        .map(|(package, site)| ImagePackage {
            chart: &package.chart,
            manifest: &package.manifest,
            archive: &package.package,
            site: site.take(),
        })
        .collect();
    let (excluded_children, advertised_versions) = child_reporting(&catalog, tags, latest);
    Ok(plan_image(
        cluster,
        packages,
        &ImageOptions {
            excluded_children: &excluded_children,
            advertised_versions: &advertised_versions,
            ..options
        },
    )?)
}

/// Derive child reporting from unambiguous catalog rows only.
fn child_reporting(
    catalog: &[Chart],
    tags: &Tags,
    latest: bool,
) -> (BTreeSet<ReleaseName>, BTreeMap<ReleaseName, ChartTag>) {
    let mut candidates = BTreeMap::new();
    for chart in catalog {
        if let Ok(name) = ReleaseName::try_new(chart.pin.repository.name()) {
            candidates
                .entry(name)
                .and_modify(|existing| *existing = None)
                .or_insert(Some(chart));
        }
    }
    let mut excluded = BTreeSet::new();
    let mut advertised = BTreeMap::new();
    for (name, chart) in candidates {
        let Some(chart) = chart else { continue };
        if !tags.matches(&chart.metadata.tags) {
            excluded.insert(name.clone());
        }
        if latest {
            advertised.insert(name, chart.pin.version.clone());
        }
    }
    (excluded, advertised)
}

fn helm_values(ingress: LocalIngress, home: &Path, profile: &str) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    values.insert(
        "global.imageRegistry".to_owned(),
        env::var("IX_IMAGE_REGISTRY").unwrap_or_else(|_| "ghcr.io/agent-ix".to_owned()),
    );
    if let Some((primary, extra)) = ingress.hosts.split_first() {
        values.insert("global.internalBaseDomain".to_owned(), primary.clone());
        for (index, hostname) in extra.iter().enumerate() {
            values.insert(
                format!("global.extraBaseDomains[{index}]"),
                hostname.clone(),
            );
        }
    }
    if ingress.external_host_enabled
        && let Some(domain) = ingress.external_base_domain
    {
        values.insert("global.enableExternalHost".to_owned(), "true".to_owned());
        values.insert("global.externalBaseDomain".to_owned(), domain);
    }
    if let Some(url) = ingress.public_base_url {
        values.insert("global.publicBaseUrl".to_owned(), url);
    }
    if profile == "local" {
        local_mount_values(&mut values, home);
    }
    values
}

fn local_mount_values(values: &mut BTreeMap<String, String>, home: &Path) {
    const ENTRIES: [(&str, &str, &str, &str); 7] = [
        ("workspace", "IX_WORKSPACE_ROOT", "dev", "/workspace"),
        ("gcpCreds", "IX_GCP_CREDS_DIR", ".gcp", "/var/ix/gcp"),
        (
            "dockerSock",
            "IX_DOCKER_SOCK",
            "/var/run/docker.sock",
            "/var/run/docker-host/docker.sock",
        ),
        (
            "vaultKeys",
            "IX_VAULT_KEYS_DIR",
            ".ix/vault-keys",
            "/var/ix/vault-keys",
        ),
        (
            "paperclipData",
            "IX_PAPERCLIP_DATA_DIR",
            ".ix/paperclip/data",
            "/paperclip",
        ),
        (
            "paperclipDb",
            "IX_PAPERCLIP_DB_DIR",
            ".ix/paperclip/db",
            "/var/lib/postgresql/data",
        ),
        (
            "ageVault",
            "IX_AGE_VAULT_DATA_DIR",
            ".ix/age-vault/data",
            "/vault",
        ),
    ];
    for (name, environment, default, container) in ENTRIES {
        let host = env::var(environment)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| home.join(default).display().to_string());
        let prefix = format!("global.hostMounts.{name}");
        let container = if name == "workspace" {
            &host
        } else {
            container
        };
        values.insert(format!("{prefix}.type"), "hostPath".to_owned());
        values.insert(format!("{prefix}.containerPath"), container.to_owned());
        values.insert(format!("{prefix}.hostPath"), host);
        match name {
            "workspace" => {
                values.insert(format!("{prefix}.envVar"), "WORKSPACE_ROOT".to_owned());
            }
            "gcpCreds" => {
                values.insert(format!("{prefix}.readOnly"), "true".to_owned());
            }
            "vaultKeys" | "paperclipData" | "paperclipDb" | "ageVault" => {
                values.insert(
                    format!("{prefix}.hostPathType"),
                    "DirectoryOrCreate".to_owned(),
                );
            }
            _ => (),
        }
    }
}

fn invalid(message: &'static str) -> DeployError {
    DeployError::new(DeployErrorCode::Invalid, message)
}

fn unavailable(message: impl Into<Box<str>>) -> DeployError {
    DeployError::new(DeployErrorCode::Unavailable, message)
}
