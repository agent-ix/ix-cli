// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host composition for target-bound deployment planning and operations.

mod catalog;
mod exposure;
mod halt;
mod init;
mod live;
mod managed;
mod operations;
mod progress;
mod servers;

#[cfg(all(test, target_os = "linux"))]
#[path = "deployment_tests.rs"]
mod tests;

#[cfg(test)]
mod k3d_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsStr;
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::ArgMatches;
use ix_cluster::{
    Cluster, Context, DeploymentContext, Executor, HostPorts, KubernetesApi, Program,
    SystemExecutor, Target,
};
use ix_config::{ConfigRoots, ConfigStore, LOCAL, LocalIngress};
use ix_deploy::{
    Change, DeployError, DeployErrorCode, DeployEvent, Helm, ImageOptions, ImagePackage,
    ModuleServers, Plan, Preview, PreviewMode, ReleaseName, SourceOptions, SourceRequest, Values,
    plan_image, plan_source, read_values,
};
use ix_discovery::{
    AuthorizedCharts, Chart, ChartRepository, ChartSource, ChartTag, DeployableRole,
    DeployableSelector, DiscoveredDeployable, DiscoveryError, DiscoveryErrorCode, DiscoveryMode,
    Ghcr, GhcrOrganization, Namespace, PublicChartSource, RegistryCredentialLookup, StoredChart,
    select_discovered,
};
use ix_lifecycle::EventSink;
use ix_marketplace::lifecycle::{
    ArtifactLimits, AuthorityStore, CanonicalAdmission, Installer, LocalArtifacts,
};
use ix_marketplace::{
    CatalogError, CatalogSource, ContributionKey, ContributionKind, ContributionOffer,
    ContributionSearchReport, ModuleId, SearchMode,
};
use ix_trace_rs::implements;

pub(crate) use catalog::{chart_packages, list, refresh};
pub(crate) use halt::{remove_observed, run_observed as halt_observed};
pub(crate) use init::run_observed as init_observed;
pub(crate) use operations::{LocalOperation, local_operations};

use crate::cluster::Ambient;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use catalog::{Catalog, OfflineCharts};
use exposure::{Routes, TunnelRoutes};

/// Selection and overrides of one local operation.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent command option"
)]
struct Selected<'a> {
    rule: Option<managed::Rule>,
    names: Vec<String>,
    /// Installed profile, bundle or server in place of names.
    module: Option<(ModuleId, ContributionKey)>,
    from_source: bool,
    namespace: Option<Namespace>,
    tags: Tags,
    image_tag: Option<&'a str>,
    latest: bool,
    refresh: bool,
    offline: bool,
    expose: bool,
    /// Marketplace servers that a short name can also mean. Only `up` takes names that need them.
    servers: Option<ContributionSearchReport>,
}

impl<'a> Selected<'a> {
    /// Cataloged releases with the defaults of every option.
    fn releases(names: Vec<String>) -> Self {
        Self {
            names,
            rule: None,
            module: None,
            from_source: false,
            namespace: None,
            tags: Tags::default(),
            image_tag: None,
            latest: false,
            refresh: false,
            offline: false,
            expose: false,
            servers: None,
        }
    }

    /// Read only the arguments that every operation on services accepts.
    fn named(args: &ArgMatches) -> Result<Self, DeployError> {
        Ok(Self {
            from_source: args.get_flag("from-source") || args.get_flag("src"),
            namespace: args
                .get_one::<String>("namespace")
                .map(|name| name.trim())
                .filter(|name| !name.is_empty())
                .map(Namespace::try_new)
                .transpose()
                .map_err(|_| invalid("Invalid requested deployment namespace."))?,
            ..Self::releases(collected(args, "services"))
        })
    }

    /// Read a deployment selection. The names of an image selection need every catalog.
    #[implements("FR-092-AC-5", "FR-186-AC-3", "FR-19490-AC-3")]
    fn deployment(
        systems: &impl Systems,
        args: &'a ArgMatches,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    ) -> Result<Self, HostError> {
        let mut selected = Self {
            module: module_selection(args)?,
            tags: Tags {
                include: collected(args, "include-tag"),
                exclude: collected(args, "exclude-tag"),
            },
            image_tag: args.get_one::<String>("tag").map(String::as_str),
            latest: args.get_flag("latest"),
            refresh: args.get_flag("refresh"),
            offline: args.get_flag("offline"),
            expose: args.get_flag("expose"),
            ..Self::named(args)?
        };
        if let Some(policy) = systems.up_policy()? {
            policy.enforce(&mut selected, args.get_flag("project"))?;
        }
        if systems.k3d_target().is_some() {
            admit_k3d_selection(&selected)?;
        }
        if selected.has_short_names() {
            let preview = ["plan", "diff", "dry-run"]
                .into_iter()
                .any(|mode| args.get_flag(mode));
            let mode = if selected.offline || preview {
                SearchMode::Offline
            } else if selected.refresh {
                SearchMode::Refresh
            } else {
                SearchMode::CacheFirst
            };
            let roots = crate::config::invocation_roots(args)?;
            let servers = servers::search(systems, &roots, mode)?;
            crate::marketplace::note_skipped(output, servers.skipped())?;
            selected.servers = Some(servers);
        }
        Ok(selected)
    }

    /// Whether the catalogs decide what a name of this image selection means.
    fn has_short_names(&self) -> bool {
        !self.from_source
            && self.module.is_none()
            && self.names.iter().all(|name| name != "all")
            && self.names.iter().any(|name| !name.starts_with("oci://"))
    }

    /// The selection as the operator wrote it.
    fn title(&self) -> String {
        self.module.as_ref().map_or_else(
            || self.names.join(", "),
            |(module, contribution)| format!("{module}:{}", contribution.name.as_str()),
        )
    }

    /// Whether no name restricts the selection.
    #[implements("FR-161-AC-1")]
    fn is_complete(&self) -> Result<bool, DeployError> {
        let all = self.names.iter().any(|name| name == "all");
        if all && self.names.iter().any(|name| name != "all") {
            return Err(halt::mixed());
        }
        Ok(self.module.is_none() && (all || self.names.is_empty()))
    }
}

/// Systems outside the host that a local operation reaches.
pub(crate) trait Systems {
    fn k3d_target(&self) -> Option<&Target> {
        None
    }

    fn up_policy(&self) -> Result<Option<managed::Policy>, DeployError> {
        managed::system()
    }
    /// Marketplace registrations whose servers share the deployable names.
    fn catalog_sources(&self, roots: &ConfigRoots) -> Result<Vec<CatalogSource>, CatalogError> {
        crate::secrets::catalog::configured_sources(roots.user())
    }
    type Executor: Executor + Sync;
    type Charts<'a>: ChartSource + PublicChartSource
    where
        Self: 'a;

    /// Run work on the selected cluster.
    fn on_cluster<T>(
        &self,
        work: impl FnOnce(&Self::Executor, &Cluster<'_, Self::Executor>) -> Result<T, HostError>,
    ) -> Result<T, HostError>;

    /// Open the Kubernetes API of a verified context.
    fn api(&self, context: &Context) -> Result<Box<dyn KubernetesApi>, ix_cluster::Error>;

    /// Chart registry that reads with the credential of `tokens`.
    fn charts<'a>(
        &'a self,
        tokens: &'a dyn RegistryCredentialLookup,
    ) -> Result<Self::Charts<'a>, HostError>;
}

/// The cluster that the environment selects and the public chart registry.
#[derive(Default)]
pub(crate) struct Process {
    /// Whether the invocation refuses to download a missing cluster program.
    offline: bool,
    k3d: Option<Target>,
}

impl Process {
    #[implements("FR-216-AC-4", "FR-19490-AC-3")]
    pub(crate) fn local(args: &ArgMatches, route: &[&str]) -> Result<Self, HostError> {
        // Not every local route defines the flag.
        let offline = matches!(args.try_get_one::<bool>("offline"), Ok(Some(true)));
        let k3d = k3d_target(
            route,
            env::var_os("IX_K3D_CLUSTER_NAME").as_deref(),
            env::var_os("IX_KIND_CLUSTER_NAME").as_deref(),
        )?;
        Ok(Self { offline, k3d })
    }
}

fn k3d_target(
    route: &[&str],
    k3d: Option<&OsStr>,
    kind: Option<&OsStr>,
) -> Result<Option<Target>, HostError> {
    let Some(name) = k3d else { return Ok(None) };
    if kind.is_some() {
        return Err(
            invalid("Select only one of IX_K3D_CLUSTER_NAME and IX_KIND_CLUSTER_NAME.").into(),
        );
    }
    if !matches!(route, ["up"] | ["release", "remove"]) {
        return Err(invalid(
            "IX_K3D_CLUSTER_NAME applies only to module deployment and exact release removal.",
        )
        .into());
    }
    Ok(Some(Target::existing_k3d(name)?))
}

impl Systems for Process {
    type Executor = SystemExecutor;
    type Charts<'a> = AuthorizedCharts<'a>;

    fn k3d_target(&self) -> Option<&Target> {
        self.k3d.as_ref()
    }

    fn on_cluster<T>(
        &self,
        work: impl FnOnce(&SystemExecutor, &Cluster<'_, SystemExecutor>) -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        let target = match self.k3d_target() {
            Some(target) => target.clone(),
            None => Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?,
        };
        let ambient = Ambient::capture()?;
        let executor = SystemExecutor::process()?.offline(self.offline);
        let cluster = Cluster::connect(&executor, target, ambient.environment())?;
        work(&executor, &cluster)
    }

    /// Use the inline authority of the context.
    fn api(&self, context: &Context) -> Result<Box<dyn KubernetesApi>, ix_cluster::Error> {
        Ok(Box::new(context.api()?))
    }

    fn charts<'a>(
        &'a self,
        tokens: &'a dyn RegistryCredentialLookup,
    ) -> Result<AuthorizedCharts<'a>, HostError> {
        Ok(AuthorizedCharts::new(Ghcr::new(tokens)?))
    }
}

#[implements(
    "FR-105-AC-1",
    "FR-106-AC-4",
    "FR-114-AC-1",
    "FR-114-AC-2",
    "FR-19490-AC-3"
)]
pub(crate) fn run_observed(
    systems: &impl Systems,
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
    events: &mut dyn EventSink<DeployEvent>,
) -> Result<ExitCode, HostError> {
    let selected = Selected::deployment(systems, args, output)?;
    if selected.is_complete()? {
        return Err(if selected.from_source {
            unavailable("Source deployment requires explicitly named checkouts.")
        } else {
            invalid(
                "Image deployment requires explicitly named releases. ix local list shows them.",
            )
        }
        .into());
    }
    if selected.expose {
        let authority = crate::tunnel::distribution(&crate::config::invocation_roots(args)?);
        exposure::admit(&selected, &authority)?;
    }
    let inputs = Inputs::with_target(args, DataOwner::Recorded, systems.k3d_target())?;
    let mode = if args.get_flag("plan") {
        PreviewMode::Plan
    } else if args.get_flag("diff") {
        PreviewMode::Diff
    } else if args.get_flag("dry-run") {
        PreviewMode::DryRun
    } else {
        return live::run(systems, &inputs, &selected, args, output, events).map(|(exit, _)| exit);
    };
    systems.on_cluster(|executor, cluster| {
        executor.obtain(Program::Helm)?;
        let bound = cluster.deployment_context()?;
        let inputs = inputs.on_ports(bound.published_ports());
        let plan = if let Some(module) = &selected.module {
            let cluster = bound.identity().to_string();
            with_installer(args, &inputs.roots, |installer| {
                inputs.module_plan(&selected, cluster, module, installer)
            })?
        } else if selected.from_source {
            inputs.source_plan(&selected, bound.identity().to_string())?
        } else {
            // A preview has no authority to read the operator's registry credential.
            let registry = Ghcr::anonymous()?;
            inputs.preview_plan(&selected, bound.identity().to_string(), &registry)?
        };
        let authority = crate::tunnel::distribution(&inputs.roots);
        let routes = TunnelRoutes {
            executor,
            roots: &inputs.roots,
            authority: &authority,
        };
        let preview = previewed(executor, &routes, &bound, plan, mode)?;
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
    })
}

fn admit_k3d_selection(selected: &Selected<'_>) -> Result<(), DeployError> {
    if selected.module.is_none() || selected.from_source || selected.expose {
        return Err(invalid(
            "A k3d deployment requires --profile, --bundle or --server without source mode or --expose.",
        ));
    }
    Ok(())
}

/// Compare a plan, with the tunnel values that its deployment would carry, to the cluster.
#[implements("FR-114-AC-1", "FR-129-AC-5")]
fn previewed(
    executor: &impl Executor,
    routes: &impl Routes,
    bound: &DeploymentContext,
    mut plan: Plan,
    mode: PreviewMode,
) -> Result<Vec<Preview>, HostError> {
    let helm = Helm::new(executor);
    if mode != PreviewMode::Plan {
        plan = helm.resolve_dependencies(plan)?;
    }
    let exposed = exposure::preview(routes, bound, &mut plan)?;
    let mut preview = helm.preview(bound.context(), plan, mode)?;
    for row in &mut preview {
        row.tunnel_values = exposed.contains(&row.key);
    }
    Ok(preview)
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
        if row.tunnel_values {
            text.push_str("Tunnel: the recorded exposure stays in place\n");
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
#[derive(Clone)]
struct Inputs {
    roots: ConfigRoots,
    /// Directory that holds the `values.d` of the selected cluster.
    values_root: PathBuf,
    /// Own host data directory of the selected cluster, or `None` when it uses the shared data.
    data_root: Option<PathBuf>,
    /// Host ports on which the selected cluster answers.
    published: HostPorts,
    development_root: PathBuf,
    profile: String,
    settings: BTreeMap<String, String>,
    auth_audience: Option<String>,
    /// Configured cluster hosts, canonical first.
    hosts: Vec<String>,
    /// Host paths of the selected profile.
    mounts: Vec<HostMount>,
    /// Workloads that one operation observes at the same time.
    watchers: NonZeroUsize,
}

impl Inputs {
    #[implements("FR-107-AC-1", "FR-108-AC-1", "FR-108-AC-3")]
    fn resolve(args: &ArgMatches) -> Result<Self, HostError> {
        Self::with_data(args, DataOwner::Recorded)
    }

    fn with_data(args: &ArgMatches, owner: DataOwner) -> Result<Self, HostError> {
        Self::with_target(args, owner, None)
    }

    fn with_target(
        args: &ArgMatches,
        owner: DataOwner,
        k3d: Option<&Target>,
    ) -> Result<Self, HostError> {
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
        let watchers = snapshot
            .get("concurrency.kubectlWatch")
            .and_then(serde_json::Value::as_u64)
            .and_then(|bound| usize::try_from(bound).ok())
            .and_then(NonZeroUsize::new)
            .ok_or_else(|| invalid("local.concurrency.kubectlWatch must be a positive integer."))?;
        let hosts = ingress.hosts.clone();
        let development_root =
            env::var_os("IX_DEV_DIR").map_or_else(|| home.join("dev"), PathBuf::from);
        let (mut mounts, data_root, values_root) = if let Some(target) = k3d {
            (
                Vec::new(),
                None,
                k3d_values_root(roots.user(), target.name()),
            )
        } else {
            let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
            let data = cluster_data_root(&home, target.name(), owner);
            let values = values_root(roots.user(), target.name(), data.is_some());
            (HostMount::of_profile(&profile, &home), data, values)
        };
        if let Some(root) = &data_root {
            let shared = home.join(".ix");
            for mount in &mut mounts {
                if let Ok(below) = Path::new(&mount.host).strip_prefix(&shared) {
                    mount.host = root.join(below).display().to_string();
                }
            }
        }
        Ok(Self {
            settings: helm_values(&ingress, &mounts),
            values_root,
            data_root,
            published: HostPorts::default(),
            roots,
            development_root,
            profile,
            auth_audience,
            hosts,
            mounts,
            watchers,
        })
    }

    /// The inputs for a cluster that publishes HTTP and HTTPS on these host ports.
    #[implements("FR-184-AC-6")]
    fn on_ports(&self, ports: HostPorts) -> Self {
        let mut inputs = Self {
            published: ports,
            ..self.clone()
        };
        if let Some(base) = inputs.settings.get_mut("global.publicBaseUrl")
            && let Some(address) = published_address(base, &self.hosts, ports)
        {
            *base = address;
        }
        inputs
    }

    /// Name the published HTTP port in the default address of identity.
    ///
    /// Without a configured public address, the identity chart uses `http://` and its own
    /// host, so its links would reach port 80 of another cluster.
    #[implements("FR-184-AC-6")]
    fn address_identity(&self, mut plan: Plan) -> Result<Plan, HostError> {
        const ADDRESS: &str = "global.publicBaseUrl";
        let Some(domain) = self
            .settings
            .get("global.internalBaseDomain")
            .filter(|_| self.published.http() != 80 && !self.settings.contains_key(ADDRESS))
        else {
            return Ok(plan);
        };
        let address = format!("http://identity.{domain}:{}", self.published.http());
        let values = serde_json::json!({"global": {"publicBaseUrl": address}});
        let unaddressed = plan
            .releases()
            .iter()
            .filter(|release| {
                matches!(release.key().name().as_str(), "auth" | "identity")
                    && release.value_text(&["global", "publicBaseUrl"]).is_none()
            })
            .map(|release| release.key().clone())
            .collect::<Vec<_>>();
        for key in unaddressed {
            plan.add_values(&key, &values)?;
        }
        Ok(plan)
    }

    fn source_plan(&self, selected: &Selected<'_>, cluster: String) -> Result<Plan, HostError> {
        let names = selected
            .names
            .iter()
            .map(|name| ReleaseName::try_new(name))
            .collect::<Result<Vec<_>, _>>()?;
        let configured_tag = env::var("IX_IMAGE_TAG").unwrap_or_else(|_| "latest".to_owned());
        self.address_identity(plan_source(SourceRequest {
            cluster,
            development_root: &self.development_root,
            config_root: &self.values_root,
            names: &names,
            options: SourceOptions {
                namespace: selected.namespace.clone(),
                include_tags: &selected.tags.include,
                exclude_tags: &selected.tags.exclude,
                profile: &self.profile,
                image_tag: selected.image_tag.unwrap_or(&configured_tag),
                settings: &self.settings,
                auth_audience: self.auth_audience.as_deref(),
                refresh: selected.refresh,
                offline: selected.offline,
            },
        })?)
    }

    /// Plan image charts from cached metadata and, unless offline, public packages.
    #[implements("FR-114-AC-1", "FR-114-AC-2")]
    fn preview_plan(
        &self,
        selected: &Selected<'_>,
        cluster: String,
        packages: &dyn PublicChartSource,
    ) -> Result<Plan, HostError> {
        let catalog = Catalog::open(&self.roots)?;
        let charts = catalog_charts(&catalog, selected, &OfflineCharts, DiscoveryMode::Offline)?;
        refuse_servers(&charts, selected)?;
        self.plan_images(&catalog, &charts, selected, cluster, packages)
    }

    /// Plan image charts from metadata that may be read from the registry again.
    #[implements("FR-162-AC-7")]
    fn live_plan(
        &self,
        selected: &Selected<'_>,
        cluster: String,
        registry: &(impl ChartSource + PublicChartSource),
    ) -> Result<Plan, HostError> {
        let catalog = Catalog::open(&self.roots)?;
        let public = selected.names.iter().all(|name| name.starts_with("oci://"));
        let mode = if selected.offline || public {
            DiscoveryMode::Offline
        } else if selected.refresh {
            DiscoveryMode::Refresh
        } else {
            DiscoveryMode::CacheFirst
        };
        let charts = catalog_charts(&catalog, selected, registry, mode)?;
        refuse_servers(&charts, selected)?;
        self.plan_images(&catalog, &charts, selected, cluster, registry)
    }

    /// Plan the servers of an installed module selection from its pinned receipts.
    #[implements("FR-181-AC-2", "FR-181-AC-3", "FR-181-AC-4", "FR-181-AC-10")]
    fn module_plan(
        &self,
        selected: &Selected<'_>,
        cluster: String,
        (module, contribution): &(ModuleId, ContributionKey),
        installer: &Installer<'_, CanonicalAdmission>,
    ) -> Result<Plan, HostError> {
        let mut servers = ModuleServers::select(installer, module, contribution)?;
        if let Some(rule) = &selected.rule {
            rule.verify(&mut servers, &self.settings)?;
        }
        let mut sites = BTreeMap::new();
        for name in servers.names() {
            if let Some(site) = site_values(&self.values_root, name)? {
                if selected.rule.is_some() {
                    return Err(managed::denied().into());
                }
                sites.insert(name.clone(), site);
            }
        }
        let plan = servers.plan(
            installer,
            cluster,
            &sites,
            &|metadata| selected.tags.matches(&metadata.tags),
            &ImageOptions {
                namespace: selected.namespace.clone(),
                image_tag: selected
                    .rule
                    .as_ref()
                    .map(|r| r.tag.as_str())
                    .or(selected.image_tag),
                settings: selected
                    .rule
                    .as_ref()
                    .map_or(&self.settings, |r| &r.settings),
                auth_audience: self
                    .auth_audience
                    .as_deref()
                    .filter(|_| selected.rule.is_none()),
                excluded_children: &BTreeSet::new(),
                advertised_versions: &BTreeMap::new(),
            },
        )?;
        if selected.rule.is_some()
            && plan
                .releases()
                .iter()
                .any(|release| Some(release.key().namespace()) != selected.namespace.as_ref())
        {
            return Err(managed::denied().into());
        }
        Ok(plan)
    }

    /// Select, acquire and plan image charts. Remote reads need `registry`.
    fn plan_images(
        &self,
        catalog: &Catalog,
        charts: &[Chart],
        selected: &Selected<'_>,
        cluster: String,
        registry: &dyn PublicChartSource,
    ) -> Result<Plan, HostError> {
        let acquired = self.acquire(catalog, charts, selected, registry)?;
        self.compile(&acquired, selected, cluster)
    }

    /// Read the operator values of every selected chart, then its verified package.
    #[implements("FR-107-AC-2", "FR-108-AC-2", "FR-113-AC-1", "FR-114-AC-1")]
    fn acquire(
        &self,
        catalog: &Catalog,
        charts: &[Chart],
        selected: &Selected<'_>,
        registry: &dyn PublicChartSource,
    ) -> Result<Acquired, HostError> {
        let source = (!selected.offline).then_some(registry);
        let tags = &selected.tags;
        let mut selections = Vec::new();
        for name in &selected.names {
            let selection = match explicit_repository(name)? {
                Some((organization, repository)) => Selection::Public(organization, repository),
                None => Selection::Cataloged(cataloged(charts, name)?),
            };
            let release = match &selection {
                Selection::Public(_, repository) => repository.name(),
                Selection::Cataloged(chart) => chart.pin.repository.name(),
            };
            let site = site_values(&self.values_root, &ReleaseName::try_new(release)?)?;
            selections.push((selection, site));
        }
        let mut packages = Vec::new();
        for (selection, site) in selections {
            let (package, anonymous_public) = match selection {
                Selection::Public(organization, repository) => {
                    select_public(catalog, charts, source, &organization, &repository)?
                }
                Selection::Cataloged(chart) => {
                    (catalog.packages.package(source, chart.pin.clone())?, false)
                }
            };
            let metadata = &package.chart.metadata;
            if metadata.role == DeployableRole::Service && !tags.matches(&metadata.tags) {
                return Err(invalid(
                    "A selected image service does not match the requested tag filters.",
                )
                .into());
            }
            packages.push((package, site, anonymous_public));
        }
        let (excluded_children, advertised_versions) =
            child_reporting(charts, tags, selected.latest);
        Ok(Acquired {
            packages,
            excluded_children,
            advertised_versions,
        })
    }

    /// Compile acquired charts into a plan for one cluster.
    #[implements("FR-107-AC-3", "FR-108-AC-2", "FR-113-AC-1")]
    fn compile(
        &self,
        acquired: &Acquired,
        selected: &Selected<'_>,
        cluster: String,
    ) -> Result<Plan, HostError> {
        let packages = acquired
            .packages
            .iter()
            .map(|(package, site, anonymous_public)| ImagePackage {
                chart: &package.chart,
                manifest: &package.manifest,
                archive: &package.package,
                site: site.clone(),
                anonymous_public: *anonymous_public,
            })
            .collect();
        self.address_identity(plan_image(
            cluster,
            packages,
            &ImageOptions {
                namespace: selected.namespace.clone(),
                image_tag: selected.image_tag,
                settings: &self.settings,
                auth_audience: self.auth_audience.as_deref(),
                excluded_children: &acquired.excluded_children,
                advertised_versions: &acquired.advertised_versions,
            },
        )?)
    }
}

/// A site values file and its content.
type SiteValues = (PathBuf, Values);

/// Verified charts with the operator's values, independent of a cluster.
struct Acquired {
    packages: Vec<(StoredChart, Option<SiteValues>, bool)>,
    excluded_children: BTreeSet<ReleaseName>,
    advertised_versions: BTreeMap<ReleaseName, ChartTag>,
}

/// Run work with the lifecycle of the scope that the invocation selects.
fn with_installer<T>(
    args: &ArgMatches,
    roots: &ConfigRoots,
    work: impl FnOnce(&Installer<'_, CanonicalAdmission>) -> Result<T, HostError>,
) -> Result<T, HostError> {
    let scope = crate::lifecycle::installed_scope(args, roots)?;
    let artifacts = LocalArtifacts::new(&[]);
    let authority = AuthorityStore::new(&scope);
    let admission = crate::installed::admission()?;
    let reservations = crate::routes::reserved_roots();
    work(&Installer::new(
        scope,
        &artifacts,
        &authority,
        Some(&admission),
        &reservations,
        ArtifactLimits::default(),
    )?)
}

/// Read an explicit repository, and tell whether the selection stayed anonymous.
///
/// A private chart has no anonymous resolution, so its cataloged pin is read as its
/// short name does.
#[implements("FR-107-AC-7")]
fn select_public(
    catalog: &Catalog,
    charts: &[Chart],
    source: Option<&dyn PublicChartSource>,
    organization: &GhcrOrganization,
    repository: &ChartRepository,
) -> Result<(StoredChart, bool), DiscoveryError> {
    let refusal = match catalog.packages.select(source, organization, repository) {
        Ok(package) => return Ok((package, true)),
        Err(error) => error,
    };
    let cataloged = charts.iter().find(|chart| {
        chart.pin.organization == *organization && chart.pin.repository == *repository
    });
    match (refusal.code(), cataloged) {
        (
            DiscoveryErrorCode::Authentication | DiscoveryErrorCode::OfflineCacheMiss,
            Some(chart),
        ) => Ok((catalog.packages.package(source, chart.pin.clone())?, false)),
        _ => Err(refusal),
    }
}

/// Cataloged charts. A selection of explicit repositories needs none.
fn catalog_charts(
    catalog: &Catalog,
    selected: &Selected<'_>,
    source: &impl ChartSource,
    mode: DiscoveryMode,
) -> Result<Vec<Chart>, HostError> {
    for name in &selected.names {
        explicit_repository(name)?;
    }
    match catalog.load(source, mode) {
        Ok(discovery) => Ok(discovery.charts),
        Err(error)
            if error.code() == DiscoveryErrorCode::OfflineCacheMiss
                && selected.names.iter().all(|name| name.starts_with("oci://")) =>
        {
            Ok(Vec::new())
        }
        Err(error) => Err(error.into()),
    }
}

/// Refuse each short name that does not mean exactly one chart across both catalogs.
///
/// A name that neither catalog has is left to the chart selection, which reports it.
#[implements("FR-092-AC-4", "FR-092-AC-5")]
fn refuse_servers(charts: &[Chart], selected: &Selected<'_>) -> Result<(), DiscoveryError> {
    let Some(servers) = &selected.servers else {
        return Ok(());
    };
    for name in selected
        .names
        .iter()
        .filter(|name| !name.starts_with("oci://"))
    {
        let refusal = match select_discovered(charts, servers, DeployableSelector::Name(name)) {
            Ok(DiscoveredDeployable::Chart(_)) => continue,
            Ok(DiscoveredDeployable::Server(offer)) => inactive(offer),
            Err(error) => match error.code() {
                DiscoveryErrorCode::Missing => continue,
                DiscoveryErrorCode::Ambiguous => match only_server(charts, servers, name) {
                    Some(offer) => inactive(offer),
                    None => DiscoveryError::new(
                        error.code(),
                        format!(
                            "{name} matches more than one chart or marketplace server. Select a \
                             chart as oci://ghcr.io/<organization>/<repository> or an installed \
                             server with --server <publisher>/<module>:<name>."
                        ),
                    ),
                },
                DiscoveryErrorCode::IncompleteCatalog => DiscoveryError::new(
                    error.code(),
                    format!(
                        "A marketplace source cannot be read ({}), so {name} can also be a server \
                         that IX does not see. Run ix marketplace refresh, or select the chart \
                         as oci://ghcr.io/<organization>/<repository>.",
                        servers
                            .failures()
                            .iter()
                            .map(|failure| failure.source.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    ),
                ),
                _ => error,
            },
        };
        return Err(refusal);
    }
    Ok(())
}

/// The offer of a name that one server has at several versions and no chart shares.
fn only_server<'s>(
    charts: &[Chart],
    servers: &'s ContributionSearchReport,
    name: &str,
) -> Option<&'s ContributionOffer> {
    let mut offers = servers
        .offers()
        .iter()
        .filter(|offer| offer.contribution.name.as_str() == name);
    let first = offers.next()?;
    let shared = charts
        .iter()
        .any(|chart| chart.pin.repository.name() == name);
    (!shared && offers.all(|offer| offer.contribution == first.contribution)).then_some(first)
}

/// Refuse a server that only an installed module can deploy.
fn inactive(offer: &ContributionOffer) -> DiscoveryError {
    let (module, name) = (&offer.contribution.module, &offer.contribution.name);
    DiscoveryError::new(
        DiscoveryErrorCode::Inactive,
        format!(
            "{name} is a server of a marketplace module. Install {module}, then select it with \
             --server {module}:{name}.",
            name = name.as_str(),
        ),
    )
}

/// Find the one cataloged chart with this release name.
fn cataloged<'c>(charts: &'c [Chart], name: &str) -> Result<&'c Chart, DeployError> {
    let mut matching = charts
        .iter()
        .filter(|chart| name == chart.pin.repository.name());
    match (matching.next(), matching.next()) {
        (Some(chart), None) => Ok(chart),
        _ => Err(invalid(
            "A chart selection is missing or ambiguous in the catalog. ix local list shows it.",
        )),
    }
}

/// Read the explicit profile, bundle or server option.
#[implements("FR-181-AC-4", "FR-181-AC-10")]
fn module_selection(args: &ArgMatches) -> Result<Option<(ModuleId, ContributionKey)>, HostError> {
    for (option, kind) in [
        ("profile", ContributionKind::Profile),
        ("bundle", ContributionKind::Bundle),
        ("server", ContributionKind::Server),
    ] {
        if let Some(selector) = args.get_one::<String>(option) {
            return ContributionKey::qualified(kind, selector).map(Some).ok_or(
                HostError::InvalidInvocation(
                    "A profile, bundle or server is written as `<publisher>/<module>:<name>`.",
                ),
            );
        }
    }
    Ok(None)
}

/// Read the operator's optional values for one release.
fn site_values(root: &Path, name: &ReleaseName) -> Result<Option<(PathBuf, Values)>, DeployError> {
    let path = root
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

#[derive(Default)]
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

fn helm_values(ingress: &LocalIngress, mounts: &[HostMount]) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    values.insert(
        "global.imageRegistry".to_owned(),
        env::var("IX_IMAGE_REGISTRY").unwrap_or_else(|_| "ghcr.io/agent-ix".to_owned()),
    );
    values.extend(ingress.chart_values());
    for mount in mounts {
        mount.chart_values(&mut values);
    }
    values
}

/// Host path that a profile shares with the kind node and the charts.
#[derive(Clone)]
struct HostMount {
    name: &'static str,
    host: String,
    /// Path in a pod, or `None` when it equals the host path.
    container: Option<&'static str>,
    /// Setting that only this mount has.
    extra: Option<(&'static str, &'static str)>,
}

/// Variables that name host data which the everyday cluster keeps.
pub(crate) const DATA_VARIABLES: [&str; 4] = [
    "IX_VAULT_KEYS_DIR",
    "IX_PAPERCLIP_DATA_DIR",
    "IX_PAPERCLIP_DB_DIR",
    "IX_AGE_VAULT_DATA_DIR",
];

/// Mount type that lets a missing host directory be created.
const CREATED: (&str, &str) = ("hostPathType", "DirectoryOrCreate");

impl HostMount {
    /// Mounts of the profile, with their path overrides from the environment.
    #[implements("FR-066-AC-1")]
    fn of_profile(profile: &str, home: &Path) -> Vec<Self> {
        if profile != "local" {
            return Vec::new();
        }
        let [vault_keys, paperclip_data, paperclip_db, age_vault] = DATA_VARIABLES;
        let mount = |name, environment, default, container, extra| Self {
            name,
            host: env::var(environment)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| home.join(default).display().to_string()),
            container,
            extra,
        };
        vec![
            mount(
                "workspace",
                "IX_WORKSPACE_ROOT",
                "dev",
                None,
                Some(("envVar", "WORKSPACE_ROOT")),
            ),
            mount(
                "gcpCreds",
                "IX_GCP_CREDS_DIR",
                ".gcp",
                Some("/var/ix/gcp"),
                Some(("readOnly", "true")),
            ),
            mount(
                "dockerSock",
                "IX_DOCKER_SOCK",
                "/var/run/docker.sock",
                Some("/var/run/docker-host/docker.sock"),
                None,
            ),
            mount(
                "vaultKeys",
                vault_keys,
                ".ix/vault-keys",
                Some("/var/ix/vault-keys"),
                Some(CREATED),
            ),
            mount(
                "paperclipData",
                paperclip_data,
                ".ix/paperclip/data",
                Some("/paperclip"),
                Some(CREATED),
            ),
            mount(
                "paperclipDb",
                paperclip_db,
                ".ix/paperclip/db",
                Some("/var/lib/postgresql/data"),
                Some(CREATED),
            ),
            mount(
                "ageVault",
                age_vault,
                ".ix/age-vault/data",
                Some("/vault"),
                Some(CREATED),
            ),
        ]
    }

    fn chart_values(&self, values: &mut BTreeMap<String, String>) {
        let mut set = |key: &str, value: &str| {
            values.insert(
                format!("global.hostMounts.{}.{key}", self.name),
                value.to_owned(),
            );
        };
        set("type", "hostPath");
        set("containerPath", self.container.unwrap_or(&self.host));
        set("hostPath", &self.host);
        if let Some((key, value)) = self.extra {
            set(key, value);
        }
    }

    /// Whether bootstrap may create the host directory.
    fn is_created(&self) -> bool {
        self.extra == Some(CREATED)
    }
}

/// Which host data a named cluster has.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DataOwner {
    /// The cluster is about to be created beside the everyday one, with its own data.
    Created,
    /// The own directory of the cluster decides.
    Recorded,
}

/// Directory of the host data that belongs to one named cluster only.
pub(crate) fn cluster_data_directory(home: &Path, name: &str) -> PathBuf {
    home.join(".ix/clusters").join(name)
}

/// Own data directory of a named cluster that runs beside the everyday one.
///
/// The directory that init makes marks the cluster for every later command. A setting
/// cannot, because the data of an existing cluster must not move.
#[implements("FR-184-AC-4")]
fn cluster_data_root(home: &Path, name: &str, owner: DataOwner) -> Option<PathBuf> {
    let root = cluster_data_directory(home, name);
    (!is_everyday(name) && (owner == DataOwner::Created || root.is_dir())).then_some(root)
}

/// Directory whose `values.d` applies to one cluster.
///
/// A cluster with its own host data has its own site values and reads no shared ones. A
/// throwaway cluster has the settings of the operator, so it reads the shared ones.
#[implements("FR-184-AC-7")]
fn values_root(config: &Path, name: &str, owns_data: bool) -> PathBuf {
    if owns_data && !crate::ephemeral::is_throwaway(name) {
        config.join("clusters").join(name)
    } else {
        config.to_owned()
    }
}

/// Directory whose `values.d` applies to one K3d cluster.
fn k3d_values_root(config: &Path, name: &str) -> PathBuf {
    config.join("clusters").join("k3d").join(name)
}

/// A public address of the cluster itself with the host port that answers it.
///
/// `None` keeps an address that names any port, whose scheme is published on its default port
/// or that belongs to another host, such as a tunnel.
#[implements("FR-184-AC-6")]
fn published_address(base: &str, hosts: &[String], ports: HostPorts) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    let host = url.host_str()?;
    let is_local = hosts.iter().any(|suffix| {
        host.strip_suffix(suffix.as_str())
            .is_some_and(|label| label.is_empty() || label.ends_with('.'))
    });
    let port = match url.scheme() {
        "https" => ports.https(),
        "http" => ports.http(),
        _ => return None,
    };
    if !is_local || names_port(base) || url.port_or_known_default() == Some(port) {
        return None;
    }
    url.set_port(Some(port)).ok()?;
    let mut address = url.to_string();
    if !base.ends_with('/') && address.ends_with('/') {
        address.pop();
    }
    Some(address)
}

/// Whether an address names a port. A parsed URL no longer shows the default one.
fn names_port(address: &str) -> bool {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    // The colons of an IPv6 host are inside its brackets.
    host.rsplit(']').next().unwrap_or(host).contains(':')
}

/// Cluster that keeps the shared host data and site values.
const EVERYDAY: &str = "platform";

fn is_everyday(name: &str) -> bool {
    name == EVERYDAY
}

fn invalid(message: &'static str) -> DeployError {
    DeployError::new(DeployErrorCode::Invalid, message)
}

fn unavailable(message: impl Into<Box<str>>) -> DeployError {
    DeployError::new(DeployErrorCode::Unavailable, message)
}

#[cfg(test)]
mod cluster_data_tests {
    use std::path::Path;

    use ix_trace_rs::trace;

    use ix_cluster::HostPorts;

    use super::{
        DATA_VARIABLES, DataOwner, HostMount, cluster_data_root, k3d_values_root,
        published_address, values_root,
    };

    #[trace("FR-184-AC-4")]
    #[test]
    fn only_a_cluster_that_init_creates_gets_its_own_data_directory() -> std::io::Result<()> {
        use DataOwner::{Created, Recorded};

        let home = tempfile::tempdir()?;
        let home = home.path();
        let own = Some(home.join(".ix/clusters/other"));
        assert_eq!(cluster_data_root(home, "platform", Created), None);
        assert_eq!(cluster_data_root(home, "other", Recorded), None);
        assert_eq!(cluster_data_root(home, "other", Created), own);
        std::fs::create_dir_all(home.join(".ix/clusters/other"))?;
        std::fs::create_dir_all(home.join(".ix/clusters/platform"))?;
        assert_eq!(cluster_data_root(home, "other", Recorded), own);
        assert_eq!(cluster_data_root(home, "platform", Recorded), None);
        Ok(())
    }

    #[trace("FR-184-AC-7")]
    #[test]
    fn a_cluster_with_its_own_data_reads_only_its_own_site_values() {
        let config = Path::new("/config/ix");
        let own = config.join("clusters/other");
        assert_eq!(values_root(config, "other", true), own);
        for (name, owns_data) in [("other", false), ("platform", false), ("ix-e2e-1f", true)] {
            assert_eq!(values_root(config, name, owns_data), config, "{name}");
        }
    }

    #[trace("FR-19490-AC-3")]
    #[test]
    fn k3d_values_root_is_separate_from_kind_cluster_values() {
        let config = Path::new("/config/ix");
        let k3d = k3d_values_root(config, "lab");
        let kind = values_root(config, "k3d-lab", true);
        assert_eq!(k3d, config.join("clusters/k3d/lab"));
        assert_ne!(k3d, kind);
    }

    #[test]
    fn k3d_values_root_is_separate_from_kind_cluster_values() {
        let config = Path::new("/config/ix");
        let k3d = config.join("clusters/k3d/lab");
        let kind = values_root(config, "k3d-lab", true);
        assert_eq!(kind, config.join("clusters/k3d-lab"));
        assert_ne!(k3d, kind);
    }

    #[trace("FR-184-AC-6")]
    #[test]
    fn a_public_address_of_the_cluster_names_its_host_port() -> Result<(), ix_cluster::Error> {
        let hosts = ["dev.ix".to_owned(), "luna.ix".to_owned()];
        let chosen = HostPorts::resolve(Some("8080"), Some("8443"))?;
        let address = |base| published_address(base, &hosts, chosen);
        for (base, expected) in [
            ("https://identity.dev.ix", "https://identity.dev.ix:8443"),
            ("https://luna.ix/app/", "https://luna.ix:8443/app/"),
            ("http://identity.dev.ix", "http://identity.dev.ix:8080"),
        ] {
            assert_eq!(address(base).as_deref(), Some(expected));
            assert_eq!(published_address(base, &hosts, HostPorts::default()), None);
        }
        for kept in [
            "https://identity.dev.ix:9443",
            "https://identity.dev.ix:443",
            "http://identity.dev.ix:80/app",
            "https://cloud.example.dev",
            "https://notdev.ix",
        ] {
            assert_eq!(address(kept), None, "{kept}");
        }
        Ok(())
    }

    #[trace("FR-185-AC-8")]
    #[test]
    fn each_mount_with_cluster_data_has_a_data_variable() {
        let mounts = HostMount::of_profile("local", Path::new("/nonexistent"));
        let created = mounts.iter().filter(|mount| mount.is_created()).count();
        assert_eq!(created, DATA_VARIABLES.len());
    }
}
