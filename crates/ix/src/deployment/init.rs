// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Native composition of `ix local init` (FR-054, FR-055 and FR-067).

mod stages;

#[cfg(all(test, target_os = "linux"))]
#[path = "init_tests.rs"]
mod tests;

use std::cell::RefCell;
use std::env;
use std::ffi::OsString;
use std::io::Write;
use std::net::IpAddr;
use std::process::ExitCode;

use clap::ArgMatches;
use ix_cli_kit::streams::Record;
use ix_cluster::{
    BootstrapCapabilities, BootstrapConfig, BootstrapRequest, BootstrapServices, CatalogEntry,
    Cluster, Context, CredentialBroker, DeploymentGuard, Error, ErrorCode, Executor, HostPorts,
    InitProgress, InitReport, ManifestSource, Mount, Target,
};
use ix_config::{CLUSTERS, ClusterPorts, ConfigSnapshot, ConfigStore};
use ix_deploy::{DeployError, DeployErrorCode, Helm, Plan, RenderMode, RenderScope};
use ix_discovery::{Chart, ChartSource, DeployableRole, DiscoveryMode, PublicChartSource};
use ix_lifecycle::EventSink;
use ix_secrets::{Keyring, SecretValue, SecretsError, SecretsErrorCode};
use ix_trace_rs::implements;
use ix_ui::{Renderer, TerminalSession};

use super::catalog::{Catalog, RegistryTokens};
use super::exposure::{Routes, TunnelRoutes};
use super::live::{Presentation, Providers, Request, converge, options, report};
use super::{Acquired, DataOwner, Inputs, Selected, Systems, invalid, unavailable};
use crate::cluster::{certificate_timeout, has_prompt, positive_seconds, snapshot};
use crate::config::process_env;
use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};
use crate::identity::{
    BootstrapReport, IdentityEvent, OpenApi, admit_render, render_bootstrap, seed_admin_observed,
};
use crate::secrets::{
    invocation_session, legacy_ghcr_value, overriding_ghcr_variable, replace_ghcr,
};
use stages::Stages;

/// Catalog name of the chart that the dedicated identity stage deploys.
const IDENTITY: &str = "auth";

/// Settings of one init, resolved before any provider call.
struct Settings {
    inputs: Inputs,
    request: BootstrapRequest,
    config: BootstrapConfig,
    apply: Request,
    /// Canonical cluster host.
    domain: String,
}

impl Settings {
    #[implements("FR-054-AC-5", "FR-066-AC-1", "FR-067-AC-1")]
    fn read(args: &ArgMatches, ports: HostPorts, owner: DataOwner) -> Result<Self, HostError> {
        let inputs = Inputs::with_data(args, owner)?;
        let local = snapshot(args)?;
        let text = |name| args.get_one::<String>(name).cloned();
        let request = BootstrapRequest {
            default_tags: strings(&local, "cluster.defaultTags")?,
            extra_apps: strings(&local, "cluster.extraApps")?,
            skip_apps: strings(&local, "cluster.skipApps")?,
            include_tag: text("include-tag"),
            exclude_tag: text("exclude-tag"),
            reconfigure_credentials: args.get_flag("reconfigure-credentials"),
            skip_auth: args.get_flag("skip-auth"),
            offline: false,
        };
        let config = BootstrapConfig {
            mounts: node_mounts(&inputs)?,
            hosts: inputs.hosts.clone(),
            ports,
            cert_manager: ManifestSource::cert_manager(&version(
                "IX_CERT_MANAGER_VERSION",
                "v1.14.5",
            )?)?,
            ingress: ManifestSource::ingress_nginx(&version(
                "IX_INGRESS_NGINX_VERSION",
                "v1.15.1",
            )?)?,
            cert_manager_timeout: positive_seconds("IX_CERT_MANAGER_TIMEOUT_SECONDS", 180)?,
            ingress_timeout: positive_seconds("IX_INGRESS_NGINX_TIMEOUT_SECONDS", 180)?,
            certificate_timeout: certificate_timeout()?,
        };
        let apply = Request {
            certificates: config.certificate_timeout,
            options: options(inputs.watchers)?,
            continue_on_error: false,
            presentation: Presentation::Init,
        };
        let domain = inputs
            .hosts
            .first()
            .cloned()
            .ok_or_else(|| invalid("Init requires a configured cluster host."))?;
        Ok(Self {
            inputs,
            request,
            config,
            apply,
            domain,
        })
    }
}

/// Host ports of this cluster: the flag, the variable, its configuration entry, then 80 and 443.
///
/// Also returns whether the operator chose one of them.
#[implements("FR-184-AC-1")]
fn host_ports(
    args: &ArgMatches,
    environment: &dyn Fn(&str) -> Option<OsString>,
    configured: ClusterPorts,
) -> Result<(HostPorts, bool), Error> {
    let selected = |flag, variable, entry| {
        args.get_one::<String>(flag)
            .cloned()
            .or_else(|| {
                environment(variable)
                    .filter(|value| !value.is_empty())
                    .map(|value| value.to_string_lossy().into_owned())
            })
            .or(entry)
    };
    let http = selected("http-port", "IX_CLUSTER_HTTP_PORT", configured.http);
    let https = selected("https-port", "IX_CLUSTER_HTTPS_PORT", configured.https);
    let ports = HostPorts::resolve(http.as_deref(), https.as_deref())?;
    Ok((ports, http.is_some() || https.is_some()))
}

/// The configured ports of the cluster that this invocation selects.
fn configured_ports(args: &ArgMatches) -> Result<ClusterPorts, HostError> {
    let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let namespaces = [CLUSTERS];
    let store = ConfigStore::new(crate::config::invocation_roots(args)?, &namespaces)?;
    let snapshot = store.snapshot(CLUSTERS.id().as_str(), &process_env, &[])?;
    Ok(ClusterPorts::resolve(snapshot, target.name())?)
}

/// Whether this init creates a cluster with its own host data.
///
/// An existing cluster keeps the data that it has, whatever ports are set now.
#[implements("FR-184-AC-4")]
fn data_owner(systems: &impl Systems, chosen: bool) -> Result<DataOwner, HostError> {
    if !chosen {
        return Ok(DataOwner::Recorded);
    }
    systems.on_cluster(|_, cluster| {
        Ok(if cluster.exists()? {
            DataOwner::Recorded
        } else {
            DataOwner::Created
        })
    })
}

fn strings(local: &ConfigSnapshot, key: &str) -> Result<Vec<String>, DeployError> {
    local
        .get(key)
        .and_then(serde_json::Value::as_array)
        .and_then(|values| {
            values
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect()
        })
        .ok_or_else(|| invalid("A default release setting is not a list of names."))
}

fn version(name: &str, default: &str) -> Result<String, Error> {
    match env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) | Err(env::VarError::NotPresent) => Ok(default.to_owned()),
        Err(env::VarError::NotUnicode(_)) => Err(Error::new(
            ErrorCode::Invalid,
            format!("{name} must be a release version."),
        )),
    }
}

/// Bind mounts of the kind node, one for each distinct host path of the profile.
#[implements("FR-054-AC-5", "FR-066-AC-1")]
fn node_mounts(inputs: &Inputs) -> Result<Vec<Mount>, Error> {
    let mut paths: Vec<(&str, bool)> = Vec::new();
    for mount in &inputs.mounts {
        if let Some((_, created)) = paths.iter_mut().find(|(path, _)| *path == mount.host) {
            *created |= mount.is_created();
        } else {
            paths.push((&mount.host, mount.is_created()));
        }
    }
    paths
        .into_iter()
        .map(|(path, created)| Mount::try_new(path.into(), created))
        .collect()
}

/// The person who runs init.
trait Operator {
    /// Read one masked value, or nothing when nobody can answer.
    fn ask(&self, question: &str) -> Result<Option<SecretValue>, HostError>;

    /// Show a warning above the running stages.
    fn warn(&self, record: Record<'_>) -> Result<(), HostError>;
}

/// What the providers observed, kept outside the bootstrap controller.
#[derive(Default)]
struct Observed {
    /// Typed cause of the failure that the controller reports.
    failure: Option<HostError>,
    /// Result text of the applied releases.
    releases: String,
    seed: Option<BootstrapReport>,
}

/// Keep the typed failure and give the controller its stage outcome.
fn stage<T>(observed: &RefCell<Observed>, result: Result<T, HostError>) -> Result<T, Error> {
    result.map_err(|failure| {
        let code = if failure.is_interrupted() {
            ErrorCode::Interrupted
        } else {
            ErrorCode::Failed
        };
        let outcome = Error::new(code, failure.to_string());
        observed.borrow_mut().failure = Some(failure);
        outcome
    })
}

/// Registry credential of one init.
struct Credentials<'a, K, V> {
    tokens: &'a RegistryTokens<'a, K, V>,
    operator: &'a dyn Operator,
    inputs: &'a Inputs,
    environment: &'a dyn Fn(&str) -> Option<OsString>,
    cancelled: &'a dyn Fn() -> bool,
    observed: &'a RefCell<Observed>,
}

impl<K: Keyring, V: Fn(&str) -> Option<OsString>> Credentials<'_, K, V> {
    #[implements("FR-054-AC-6", "FR-067-AC-2", "FR-067-AC-5")]
    fn bind(&self, forced: bool) -> Result<(), HostError> {
        if !forced && let Some(value) = self.tokens.token()? {
            self.tokens.bind(value);
            return Ok(());
        }
        let answer = self
            .operator
            .ask("GitHub Container Registry token")?
            .ok_or_else(no_terminal)?;
        let value = SecretValue::new(answer.expose_secret().trim());
        if value.expose_secret().is_empty() {
            return Err(SecretsError::from(SecretsErrorCode::EmptyValue).into());
        }
        replace_ghcr(
            self.tokens.session(),
            &self.inputs.roots,
            &value,
            self.cancelled,
        )?;
        self.tokens.bind(value);
        match overriding_ghcr_variable(self.environment) {
            Some(name) => self.operator.warn(Record::warning(
                "registry_token_overridden",
                &format!(
                    "The new registry token is stored. Later commands use {name} while it is set."
                ),
            )),
            None => Ok(()),
        }
    }
}

fn no_terminal() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Registry credential setup requires a terminal. Set IX_GHCR_TOKEN or run ix secrets set local.ghcr-token.",
    )
}

impl<K: Keyring, V: Fn(&str) -> Option<OsString>> CredentialBroker for Credentials<'_, K, V> {
    /// The bound token stays in the registry tokens that every provider shares.
    type Credential = ();

    fn resolve(&mut self, reconfigure: bool) -> Result<(), Error> {
        stage(self.observed, self.bind(reconfigure))
    }
}

/// Cataloged app as the default selection sees it.
struct Entry<'c>(&'c Chart);

impl CatalogEntry for Entry<'_> {
    fn name(&self) -> &str {
        self.0.pin.repository.name()
    }

    fn tags(&self) -> &[String] {
        &self.0.metadata.tags
    }

    fn is_app(&self) -> bool {
        self.0.metadata.role == DeployableRole::App
    }
}

/// Releases of one deployment step with their verified charts.
struct Staged {
    selected: Selected<'static>,
    acquired: Acquired,
}

/// Releases that preflight admitted.
struct Prepared {
    /// Default releases, unless the selection is empty.
    defaults: Option<Staged>,
    identity: Option<Staged>,
}

/// Live deployment and identity providers of one init.
struct Services<'a, 'c, 'm, 't, E: Executor, C, R, N: Write> {
    providers: Providers<'a, 'c, E>,
    routes: &'a R,
    charts: &'a C,
    settings: &'a Settings,
    renderer: Renderer,
    terminal: &'a RefCell<&'m mut TerminalSession<'t, N>>,
    observed: &'a RefCell<Observed>,
    identity_events: &'a mut dyn EventSink<IdentityEvent>,
}

impl<E, C, R, N> Services<'_, '_, '_, '_, E, C, R, N>
where
    E: Executor + Sync,
    C: ChartSource + PublicChartSource,
    R: Routes,
    N: Write,
{
    /// Select, acquire and render every release before the cluster changes.
    #[implements("FR-054-AC-5", "FR-055-AC-6", "FR-067-AC-1", "FR-096-AC-5")]
    fn prepare(&self, target: &Target, request: &BootstrapRequest) -> Result<Prepared, HostError> {
        let catalog = Catalog::open(&self.settings.inputs.roots)?;
        let charts = catalog.load(self.charts, DiscoveryMode::CacheFirst)?.charts;
        let entries = charts.iter().map(Entry).collect::<Vec<_>>();
        let names = request
            .select_default_apps(&entries, |name| {
                entries.iter().find(|entry| entry.name() == name)
            })?
            .into_iter()
            .map(|entry| entry.name().to_owned())
            .collect::<Vec<_>>();
        let defaults = if names.is_empty() {
            None
        } else {
            Some(self.acquire(&catalog, &charts, names, target)?.0)
        };
        let identity = if request.skip_auth {
            None
        } else {
            let (staged, scopes) =
                self.acquire(&catalog, &charts, vec![IDENTITY.to_owned()], target)?;
            for scope in &scopes {
                admit_render(scope)?;
            }
            Some(staged)
        };
        Ok(Prepared { defaults, identity })
    }

    fn acquire(
        &self,
        catalog: &Catalog,
        charts: &[Chart],
        names: Vec<String>,
        target: &Target,
    ) -> Result<(Staged, Vec<RenderScope>), HostError> {
        let selected = Selected::releases(names);
        let acquired = self
            .settings
            .inputs
            .acquire(catalog, charts, &selected, self.charts)?;
        let staged = Staged { selected, acquired };
        // The kind instance does not exist yet, so this plan only proves the inputs.
        let plan = self.compile(&staged, target.name().to_owned())?;
        let helm = Helm::new(self.providers.executor);
        let scopes = plan
            .releases()
            .iter()
            .map(|release| helm.render(release, RenderMode::Install))
            .collect::<Result<_, _>>()?;
        Ok((staged, scopes))
    }

    fn compile(&self, staged: &Staged, cluster: String) -> Result<Plan, HostError> {
        let plan = self
            .settings
            .inputs
            .compile(&staged.acquired, &staged.selected, cluster)?;
        Ok(Helm::new(self.providers.executor).resolve_dependencies(plan)?)
    }

    /// Apply one step under the exclusion that init lent.
    #[implements("FR-054-AC-5", "FR-055-AC-6", "FR-109-AC-1")]
    fn deploy(&self, staged: &Staged, guard: &DeploymentGuard<'_>) -> Result<(), HostError> {
        let plan = self.compile(staged, guard.deployment().identity().to_string())?;
        let title = format!("ix local init · {}", staged.selected.title());
        let mut terminal = self.terminal.borrow_mut();
        let result = converge(
            (&self.providers, self.routes),
            guard,
            plan,
            None,
            title,
            &self.settings.apply,
            &mut InvocationOutput {
                stdout: &mut Vec::<u8>::new(),
                renderer: self.renderer,
                terminal: &mut terminal,
                command_failed: false,
            },
            &mut |_| {},
        )?;
        self.observed.borrow_mut().releases.push_str(&report(
            &result.plan,
            &result.reports,
            &self.settings.inputs,
            guard.deployment(),
            self.renderer,
        ));
        self.providers.executor.check_cancelled()?;
        if result.complete {
            Ok(())
        } else {
            Err(DeployError::new(
                DeployErrorCode::Provider,
                "Init stopped because a selected release did not converge. Run ix local init again to continue.",
            )
            .into())
        }
    }
}

impl<E, C, R, N, K, V> BootstrapServices<Credentials<'_, K, V>>
    for Services<'_, '_, '_, '_, E, C, R, N>
where
    E: Executor + Sync,
    C: ChartSource + PublicChartSource,
    R: Routes,
    N: Write,
    K: Keyring,
    V: Fn(&str) -> Option<OsString>,
{
    type Plan = Prepared;

    fn preflight(
        &mut self,
        target: &Target,
        request: &BootstrapRequest,
        _credential: Option<()>,
    ) -> Result<Prepared, Error> {
        stage(self.observed, self.prepare(target, request))
    }

    fn deploy_defaults(
        &mut self,
        plan: &Prepared,
        guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error> {
        let result = plan
            .defaults
            .as_ref()
            .map_or(Ok(()), |staged| self.deploy(staged, guard));
        stage(self.observed, result)
    }

    fn deploy_identity(
        &mut self,
        plan: &Prepared,
        guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error> {
        let result = plan
            .identity
            .as_ref()
            .ok_or_else(|| unavailable("The identity release was not prepared.").into())
            .and_then(|staged| self.deploy(staged, guard));
        stage(self.observed, result)
    }

    #[implements("FR-055-AC-6")]
    fn seed_admin(&mut self, _plan: &Prepared, context: &Context) -> Result<(), Error> {
        let seed = stage(
            self.observed,
            seed_admin_observed(
                self.providers.executor,
                context,
                self.providers.api,
                &self.settings.domain,
                self.identity_events,
            )
            .map_err(HostError::from),
        )?;
        self.observed.borrow_mut().seed = Some(seed);
        Ok(())
    }
}

/// Bootstrap the selected cluster and deploy its default and identity releases.
#[implements(
    "FR-053-AC-5",
    "FR-054-AC-5",
    "FR-054-AC-6",
    "FR-055-AC-6",
    "FR-066-AC-7"
)]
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
    identity_events: &mut dyn EventSink<IdentityEvent>,
) -> Result<ExitCode, HostError> {
    crate::secrets::preflight_cluster_init(args)?;
    let (ports, chosen) = host_ports(args, &process_env, configured_ports(args)?)?;
    let settings = Settings::read(args, ports, data_owner(systems, chosen)?)?;
    let session = invocation_session(args)?;
    let tokens = RegistryTokens::new(&session, legacy_ghcr_value);
    let interactive = has_prompt(args) && output.terminal.interactive();
    if !interactive && (settings.request.reconfigure_credentials || tokens.token()?.is_none()) {
        return Err(no_terminal().into());
    }
    Host {
        settings: &settings,
        tokens: &tokens,
        environment: &process_env,
        interactive,
    }
    .start(systems, output, identity_events)
}

/// Invocation facts that the providers of one init share.
struct Host<'a, K, V> {
    settings: &'a Settings,
    tokens: &'a RegistryTokens<'a, K, V>,
    environment: &'a dyn Fn(&str) -> Option<OsString>,
    interactive: bool,
}

impl<K: Keyring, V: Fn(&str) -> Option<OsString>> Host<'_, K, V> {
    /// Connect the selected cluster, bootstrap it and publish the result.
    fn start(
        &self,
        systems: &impl Systems,
        output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
        identity_events: &mut dyn EventSink<IdentityEvent>,
    ) -> Result<ExitCode, HostError> {
        let charts = systems.charts(self.tokens)?;
        let authority = crate::tunnel::distribution(&self.settings.inputs.roots);
        systems.on_cluster(|executor, cluster| {
            let routes = TunnelRoutes {
                executor,
                roots: &self.settings.inputs.roots,
                authority: &authority,
            };
            let api = |context: &Context| systems.api(context);
            let renderer = output.renderer;
            let (result, observed) = output.terminal.share(|outer, nested| {
                let nested = RefCell::new(nested);
                let stages = RefCell::new(Stages::new(outer.progress(), &nested, self.interactive));
                let finished = self.bootstrap(
                    (executor, cluster, &api),
                    (&routes, &charts),
                    (&nested, renderer),
                    &stages,
                    identity_events,
                    &mut |event| stages.borrow_mut().observe(&event),
                );
                stages.borrow_mut().close();
                finished
            });
            publish(
                self.settings,
                cluster.target().name(),
                result,
                observed,
                output,
            )
        })
    }

    /// Run the bootstrap controller with the live providers.
    fn bootstrap<E: Executor + Sync, N: Write>(
        &self,
        (executor, cluster, api): (&E, &Cluster<'_, E>, &OpenApi<'_>),
        (routes, charts): (&impl Routes, &(impl ChartSource + PublicChartSource)),
        (terminal, renderer): (&RefCell<&mut TerminalSession<'_, N>>, Renderer),
        operator: &dyn Operator,
        identity_events: &mut dyn EventSink<IdentityEvent>,
        observe: &mut dyn FnMut(InitProgress),
    ) -> (Result<InitReport, HostError>, Observed) {
        let observed = RefCell::new(Observed::default());
        let mut credentials = Credentials {
            tokens: self.tokens,
            operator,
            inputs: &self.settings.inputs,
            environment: self.environment,
            cancelled: &|| executor.check_cancelled().is_err(),
            observed: &observed,
        };
        let mut services = Services {
            providers: Providers {
                executor,
                cluster,
                api,
                environment: self.environment,
                token: &|| {
                    self.tokens.token().map_err(|error| {
                        unavailable(format!("The registry token cannot be read: {error}"))
                    })
                },
                installer: None,
                interactive: self.interactive,
            },
            routes,
            charts,
            settings: self.settings,
            renderer,
            terminal,
            observed: &observed,
            identity_events,
        };
        let result = cluster.init(
            &self.settings.request,
            &self.settings.config,
            BootstrapCapabilities {
                credentials: &mut credentials,
                services: &mut services,
            },
            observe,
        );
        let mut observed = observed.into_inner();
        let result =
            result.map_err(|error| observed.failure.take().unwrap_or_else(|| error.into()));
        (result, observed)
    }
}

/// Write the applied releases, then the guidance of a completed init.
#[implements("FR-054-AC-5", "FR-055-AC-6")]
fn publish(
    settings: &Settings,
    cluster: &str,
    result: Result<InitReport, HostError>,
    observed: Observed,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    write_output(output.stdout, observed.releases.as_bytes())?;
    let report = result?;
    let node_ip = report.node_ip;
    if let Some(ports) = report
        .published
        .filter(|ports| *ports != HostPorts::default())
    {
        let addresses = format!(
            "HTTP: http://127.0.0.1:{}\nHTTPS: https://127.0.0.1:{}\n",
            ports.http(),
            ports.https()
        );
        write_output(output.stdout, addresses.as_bytes())?;
    }
    let rules = dns_rules(&settings.inputs.hosts, node_ip);
    render_bootstrap(cluster, observed.seed, &rules, output)
}

fn dns_rules(hosts: &[String], node: Option<IpAddr>) -> Vec<String> {
    node.map_or_else(Vec::new, |address| {
        hosts
            .iter()
            .map(|host| format!("address=/.{host}/{address}"))
            .collect()
    })
}
