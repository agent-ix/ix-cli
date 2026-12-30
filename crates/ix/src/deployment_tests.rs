// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local operations against a synthetic cluster and a synthetic registry.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use clap::ArgMatches;
use flate2::Compression;
use flate2::write::GzEncoder;
use ix_cli_kit::streams::DiagnosticsFormat;
use ix_cluster::{
    Cluster, Context, DeploymentContext, Environment, HostPorts, KubernetesApi, Target,
};
use ix_config::ConfigRoots;
use ix_deploy::synthetic::{Api, Host, with_state};
use ix_deploy::{DeployErrorCode, HaltTarget, ReleaseKey};
use ix_discovery::{
    Chart, ChartArtifact, ChartPin, ChartRepository, ChartSource, ChartTag, DeployableRole,
    DeploymentMetadata, DiscoveryError, DiscoveryErrorCode, DiscoveryMode, GhcrOrganization,
    Namespace, PublicChartSource, RegistryCredentialLookup,
};
use ix_marketplace::execution::{OperationGrant, OperationProvider as _};
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, Installer, LocalArtifacts, Revocation,
    Uninterrupted,
};
use ix_marketplace::{
    ArtifactDigest, CatalogError, CatalogSource, CatalogSourceId, InstallScope, LocalCatalogPath,
    PublisherId, SourceLocation,
};
use ix_module::protocol::{BrokerFailure, JsonObject};
use ix_secrets::{
    AgeStores, BackendMode, CredentialAddress, DeleteStatus, Keyring, Presence, SecretValue,
    SecretsError, Session,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

use super::catalog::{self, Catalog, Filters, RegistryTokens};
use super::exposure::Routes;
use super::halt::{self, Selection};
use super::live::{self, Providers, Request};
use super::{Inputs, PreviewMode, Selected, Systems, describe, local_operations, previewed};
use crate::diagnostics::HostError;
use crate::dispatch::InvocationOutput;
use crate::module_tests::stack;
use crate::terminal::Terminal;

#[path = "deployment_tests/certificates.rs"]
mod certificates;

/// Result of one operation with its two output streams.
pub(super) type Ran = Result<(Result<ExitCode, HostError>, String, String), Box<dyn Error>>;
pub(super) type Test = Result<(), Box<dyn Error>>;

pub(super) const CONFIG: &str =
    "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: NAME\ndata:\n  mode: first\n";
pub(super) const WORKLOAD: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: NAME\nspec:\n  selector:\n    matchLabels:\n      app: NAME\n  template:\n    metadata:\n      labels:\n        app: NAME\n    spec:\n      containers:\n        - name: main\n          image: NAME:1\n";
const INGRESS: &str = "apiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata:\n  name: NAME\nspec:\n  tls:\n    - hosts: [\"*.example.test\"]\n      secretName: tls\n  rules:\n    - host: NAME.example.test\n    - host: NAME.example.test\n    - host: NAME.plain.test\n    - host: \"*.example.test\"\n";

/// Bytes that one operation wrote to its two streams.
#[derive(Default)]
pub(super) struct Streams {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Streams {
    pub(super) fn capture<T>(
        work: impl FnOnce(&mut InvocationOutput<'_, '_, Vec<u8>, Vec<u8>>) -> T,
    ) -> (T, String, String) {
        let terminal = Terminal::piped();
        let mut streams = Self::default();
        let mut session =
            terminal.diagnostic_session(&mut streams.stderr, DiagnosticsFormat::default());
        let result = work(&mut InvocationOutput {
            stdout: &mut streams.stdout,
            renderer: terminal.stdout,
            terminal: &mut session,
            command_failed: false,
        });
        (
            result,
            String::from_utf8_lossy(&streams.stdout).into_owned(),
            String::from_utf8_lossy(&streams.stderr).into_owned(),
        )
    }
}

/// Registry double that counts its reads.
#[derive(Default)]
pub(super) struct Registry {
    pub(super) charts: Mutex<Vec<Chart>>,
    pub(super) archive: Vec<u8>,
    /// Manifest and archive of each further package.
    pub(super) others: Vec<(Vec<u8>, Vec<u8>)>,
    unavailable: AtomicBool,
    /// Whether the registry refuses the anonymous resolution of a repository.
    private: bool,
    reads: AtomicUsize,
}

pub(super) fn locked<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Registry {
    pub(super) fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }

    fn fail(&self) {
        self.unavailable.store(true, Ordering::Relaxed);
    }
}

impl ChartSource for &Registry {
    fn discover(&self, organization: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        (**self).discover(organization)
    }
}

impl PublicChartSource for &Registry {
    fn public_chart(
        &self,
        organization: &GhcrOrganization,
        repository: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        (**self).public_chart(organization, repository)
    }

    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        (**self).public_artifact(pin)
    }
}

impl ChartSource for Registry {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if self.unavailable.load(Ordering::Relaxed) {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::FetchFailed,
                "synthetic registry failure",
            ));
        }
        Ok(locked(&self.charts).clone())
    }
}

impl PublicChartSource for Registry {
    fn public_chart(
        &self,
        _: &GhcrOrganization,
        _: &ChartRepository,
    ) -> Result<Chart, DiscoveryError> {
        let (code, message) = if self.private {
            (DiscoveryErrorCode::Authentication, "synthetic refusal")
        } else {
            (
                DiscoveryErrorCode::FetchFailed,
                "unexpected public selection",
            )
        };
        Err(DiscoveryError::new(code, message))
    }

    fn public_artifact(&self, pin: &ChartPin) -> Result<ChartArtifact, DiscoveryError> {
        if self.unavailable.load(Ordering::Relaxed) {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::FetchFailed,
                "synthetic registry failure",
            ));
        }
        for (manifest, archive) in &self.others {
            if sha256(manifest) == pin.digest.as_str() {
                return ChartArtifact::verify(pin, manifest.clone(), archive.clone());
            }
        }
        ChartArtifact::verify(pin, manifest(&self.archive), self.archive.clone())
    }
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

pub(super) fn manifest(archive: &[u8]) -> Vec<u8> {
    json!({
        "schemaVersion": 2,
        "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
        "layers": [{
            "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
            "digest": sha256(archive), "size": archive.len(),
        }],
        "annotations": {"org.agent-ix.deployable": "app"},
    })
    .to_string()
    .into_bytes()
}

fn umbrella(children: &[(&str, &str)]) -> Result<Vec<u8>, Box<dyn Error>> {
    packaged("suite", children)
}

/// Package an umbrella chart. Each child has a name and one template.
pub(super) fn packaged(name: &str, children: &[(&str, &str)]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut root = format!("apiVersion: v2\nname: {name}\nversion: 1.0.0\ndependencies:\n");
    let mut files = Vec::new();
    for (child, template) in children {
        root.push_str("  - name: ");
        root.push_str(child);
        root.push_str("\n    version: 1.0.0\n");
        files.push((
            format!("{name}/charts/{child}/Chart.yaml"),
            format!("apiVersion: v2\nname: {child}\nversion: 1.0.0\n"),
        ));
        files.push((
            format!("{name}/charts/{child}/templates/main.yaml"),
            template.replace("NAME", child),
        ));
    }
    files.push((format!("{name}/Chart.yaml"), root));
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, text) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len().try_into()?);
        header.set_mode(0o600);
        header.set_cksum();
        archive.append_data(&mut header, path, text.as_bytes())?;
    }
    Ok(archive.into_inner()?.finish()?)
}

/// One cataloged chart as `role/name@version#namespace`.
pub(super) fn chart(entry: &str, digest: &str) -> Result<Chart, Box<dyn Error>> {
    let (role, rest) = entry.split_once('/').ok_or("no role")?;
    let (name, rest) = rest.split_once('@').ok_or("no version")?;
    let (version, namespace) = rest.split_once('#').ok_or("no namespace")?;
    Ok(Chart {
        pin: ChartPin {
            organization: GhcrOrganization::try_new("agent-ix")?,
            repository: ChartRepository::try_new(&format!("charts/{name}"))?,
            version: ChartTag::try_new(version)?,
            digest: ArtifactDigest::try_new(digest)?,
        },
        metadata: DeploymentMetadata {
            role: if role == "app" {
                DeployableRole::App
            } else {
                DeployableRole::Service
            },
            namespace: Namespace::try_new(namespace)?,
            title: Some(format!("The {name} title")),
            category: None,
            tags: vec!["core".to_owned()],
            source: None,
            entry: None,
        },
    })
}

/// Tunnel controller double that records its calls.
#[derive(Default)]
struct TunnelDouble {
    /// Recorded exposure values by release.
    values: BTreeMap<&'static str, Value>,
    /// Call and release that fails.
    failing: Option<&'static str>,
    calls: Mutex<Vec<String>>,
}

impl TunnelDouble {
    fn call(&self, name: &str, key: &ReleaseKey) -> Result<(), ix_tunnel::Error> {
        let call = format!("{name} {}", key.name().as_str());
        let failing = self.failing == Some(call.as_str());
        locked(&self.calls).push(call);
        if failing {
            Err(ix_tunnel::Error::new(
                ix_tunnel::ErrorCode::Unresolved,
                "synthetic tunnel refusal",
            ))
        } else {
            Ok(())
        }
    }
}

impl Routes for TunnelDouble {
    fn prepare(
        &self,
        _: &DeploymentContext,
        key: &ReleaseKey,
    ) -> Result<Option<Value>, ix_tunnel::Error> {
        self.call("prepare", key)?;
        Ok(self.values.get(key.name().as_str()).cloned())
    }

    fn preview(
        &self,
        _: &DeploymentContext,
        key: &ReleaseKey,
    ) -> Result<Option<Value>, ix_tunnel::Error> {
        self.call("preview", key)?;
        Ok(self.values.get(key.name().as_str()).cloned())
    }

    fn finish(&self, _: &DeploymentContext, key: &ReleaseKey) -> Result<(), ix_tunnel::Error> {
        self.call("finish", key)
    }

    fn expose(
        &self,
        _: &DeploymentContext,
        key: &ReleaseKey,
    ) -> Result<ix_tunnel::Hostname, ix_tunnel::Error> {
        self.call("expose", key)?;
        ix_tunnel::Hostname::try_new(&format!("{}.public.test", key.name().as_str()))
    }
}

/// One operator host with source checkouts, a cluster and a chart registry.
pub(super) struct Fixture {
    policy_dir: Option<std::path::PathBuf>,
    pub(super) root: TempDir,
    pub(super) host: Host,
    pub(super) api: Api,
    pub(super) registry: Registry,
    tunnel: TunnelDouble,
    password: Option<&'static str>,
    token: Option<&'static str>,
    /// Uses of the cluster, its API or the registry through a production entry point.
    reached: AtomicUsize,
    /// Marketplace registrations of this host.
    sources: Vec<CatalogSource>,
    /// Explicit target and captured authority for provider-route tests.
    target: Option<Target>,
    kubeconfig: Option<PathBuf>,
    observed_authorities: Mutex<Vec<String>>,
    observed_api_contexts: Mutex<Vec<String>>,
}

impl Systems for Fixture {
    fn k3d_target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    fn catalog_sources(&self, _: &ConfigRoots) -> Result<Vec<CatalogSource>, CatalogError> {
        Ok(self.sources.clone())
    }

    fn up_policy(&self) -> Result<Option<super::managed::Policy>, ix_deploy::DeployError> {
        use std::os::unix::fs::MetadataExt as _;
        let root = self.root.path().metadata();
        let uid = root
            .map_err(|error| super::unavailable(error.to_string()))?
            .uid();
        super::managed::load(
            self.policy_dir
                .as_deref()
                .unwrap_or(&self.root.path().join("managed")),
            uid,
        )
    }
    type Executor = Host;
    type Charts<'a> = &'a Registry;

    fn on_cluster<T>(
        &self,
        work: impl FnOnce(&Host, &Cluster<'_, Host>) -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        self.reached.fetch_add(1, Ordering::Relaxed);
        self.connect(work)
    }

    fn api(&self, context: &Context) -> Result<Box<dyn KubernetesApi>, ix_cluster::Error> {
        self.reached.fetch_add(1, Ordering::Relaxed);
        if self.target.is_some() {
            locked(&self.observed_api_contexts).push(format!(
                "{}|{}",
                context.name(),
                context.server(),
            ));
        }
        Ok(Box::new(self.api.clone()))
    }

    fn charts<'a>(
        &'a self,
        _: &'a dyn RegistryCredentialLookup,
    ) -> Result<&'a Registry, HostError> {
        self.reached.fetch_add(1, Ordering::Relaxed);
        Ok(&self.registry)
    }
}

impl Fixture {
    pub(super) fn new() -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            root: TempDir::new()?,
            policy_dir: None,
            host: Host::new(None),
            api: Api::new(),
            registry: Registry::default(),
            tunnel: TunnelDouble::default(),
            password: None,
            token: None,
            reached: AtomicUsize::new(0),
            sources: Vec::new(),
            target: None,
            kubeconfig: None,
            observed_authorities: Mutex::default(),
            observed_api_contexts: Mutex::default(),
        })
    }

    fn reached(&self) -> usize {
        self.reached.load(Ordering::Relaxed)
    }

    pub(super) fn checkout(&self, name: &str, templates: &[&str]) -> Test {
        let helm = self.root.path().join("dev").join(name).join("helm");
        let write = |path: &Path, text: String| -> Test {
            fs::create_dir_all(path.parent().ok_or("no parent")?)?;
            Ok(fs::write(path, text)?)
        };
        write(
            &helm.join("Chart.yaml"),
            format!("apiVersion: v2\nname: {name}\nversion: 1.0.0\n"),
        )?;
        write(&helm.join("values.yaml"), "value: default\n".to_owned())?;
        for (index, template) in templates.iter().enumerate() {
            write(
                &helm.join(format!("templates/{index}.yaml")),
                template.replace("NAME", name),
            )?;
        }
        Ok(())
    }

    /// Parse one route with the isolated configuration root of this host.
    pub(super) fn parse(&self, route: &[&str]) -> Result<ArgMatches, Box<dyn Error>> {
        let root = self
            .policy_dir
            .as_deref()
            .and_then(Path::parent)
            .unwrap_or_else(|| self.root.path())
            .join("config");
        let args = ["ix".into(), "--config-root".into(), root.into_os_string()]
            .into_iter()
            .chain(route.iter().map(OsString::from));
        let mut parsed = crate::routes::command().try_get_matches_from(args)?;
        while let Some((_, child)) = parsed.remove_subcommand() {
            parsed = child;
        }
        Ok(parsed)
    }

    pub(super) fn inputs(&self, args: &ArgMatches) -> Result<Inputs, HostError> {
        let mut inputs = Inputs::resolve(args)?;
        inputs.development_root = self.root.path().join("dev");
        inputs.hosts = vec!["example.test".to_owned()];
        Ok(inputs)
    }

    fn catalog(&self) -> Result<Catalog, Box<dyn Error>> {
        let args = self.parse(&["local", "list"])?;
        Ok(Catalog::open(&self.inputs(&args)?.roots)?)
    }

    fn connect<T>(
        &self,
        work: impl FnOnce(&Host, &Cluster<'_, Host>) -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        let locks = self.root.path().join("locks");
        let target = self
            .target
            .clone()
            .map_or_else(|| Target::try_new(Some("example".as_ref())), Ok)?;
        let cluster = Cluster::connect(
            &self.host,
            target,
            Environment {
                docker_context: None,
                docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
                kubeconfig: self.kubeconfig.as_deref().map(Path::as_os_str),
                lock_root: &locks,
            },
        )?;
        if self.target.is_some() {
            let bound = cluster.deployment_context()?;
            locked(&self.observed_authorities).push(format!(
                "{}|{}|{}",
                bound.target().name(),
                bound.context().name(),
                bound.context().server(),
            ));
        }
        work(&self.host, &cluster)
    }

    fn configure_k3d(&mut self) -> Test {
        const SERVER_CA: &[u8] = b"synthetic server CA";
        const SERVER_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const AGENT_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        const LOAD_BALANCER_ID: &str =
            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

        self.target = Some(Target::existing_k3d("lab".as_ref())?);
        let path = self.root.path().join("kubeconfig");
        self.kubeconfig = Some(path.clone());
        fs::write(
            path,
            serde_json::to_vec(&json!({
                "apiVersion": "v1", "kind": "Config", "current-context": "k3d-lab",
                "clusters": [{"name": "k3d-lab", "cluster": {
                    "server": "https://0.0.0.0:41627",
                    "certificate-authority-data": STANDARD.encode(SERVER_CA),
                }}],
                "contexts": [{"name": "k3d-lab", "context": {
                    "cluster": "k3d-lab", "user": "operator",
                }}],
                "users": [{"name": "operator", "user": {"token": "synthetic"}}],
            }))?,
        )?;
        let containers = json!([
            {
                "Id": SERVER_ID, "Name": "/k3d-lab-server-0",
                "Config": {"Labels": {"app": "k3d", "k3d.cluster": "lab", "k3d.role": "server"}},
                "State": {"Running": true}, "NetworkSettings": {"Ports": {}}
            },
            {
                "Id": AGENT_ID, "Name": "/k3d-lab-agent-0",
                "Config": {"Labels": {"app": "k3d", "k3d.cluster": "lab", "k3d.role": "agent"}},
                "State": {"Running": true}, "NetworkSettings": {"Ports": {}}
            },
            {
                "Id": LOAD_BALANCER_ID, "Name": "/k3d-lab-serverlb",
                "Config": {"Labels": {"app": "k3d", "k3d.cluster": "lab", "k3d.role": "loadbalancer"}},
                "State": {"Running": true}, "NetworkSettings": {"Ports": {
                    "6443/tcp": [{"HostIp": "0.0.0.0", "HostPort": "41627"}]
                }}
            }
        ]);
        locked(&self.host.replies).extend([
            (
                "label=k3d.cluster=lab --format {{.ID}}",
                format!("{SERVER_ID}\n{AGENT_ID}\n{LOAD_BALANCER_ID}"),
            ),
            (LOAD_BALANCER_ID, containers.to_string()),
            (
                "/bin/cat /var/lib/rancher/k3s/server/tls/server-ca.crt",
                String::from_utf8(SERVER_CA.to_vec())?,
            ),
        ]);
        Ok(())
    }

    fn up(&self, options: &[&str]) -> Ran {
        self.deploy(&[&["--from-source"], options].concat())
    }

    fn deploy(&self, options: &[&str]) -> Ran {
        let args = self.parse(&[&["local", "up"], options].concat())?;
        let (selected, _, notes) =
            Streams::capture(|output| Selected::deployment(self, &args, output));
        let selected = selected?;
        let inputs = self.inputs(&args)?;
        let request = Request {
            certificates: Duration::from_secs(1),
            options: ix_deploy::LiveOptions {
                watchers: inputs.watchers,
                rollout: Duration::from_secs(5),
            },
            continue_on_error: args.get_flag("continue-on-error"),
            presentation: live::Presentation::up(&args),
        };
        let (exit, stdout, stderr) = Streams::capture(|output| {
            self.connect(|executor, cluster| {
                let providers = Providers {
                    executor,
                    cluster,
                    api: &|_| Ok(Box::new(self.api.clone())),
                    environment: &|name| {
                        (name == "FIRST_PASSWORD").then_some(self.password?.into())
                    },
                    token: &|| Ok(self.token.map(SecretValue::new)),
                    installer: None,
                    interactive: false,
                };
                live::deploy(
                    (&providers, &self.tunnel),
                    &inputs,
                    &selected,
                    &self.registry,
                    &request,
                    output,
                    &mut crate::events::AppEvents::default(),
                )
                .map(|(exit, _)| exit)
            })
        });
        Ok((exit, stdout, notes + &stderr))
    }

    fn halt(&self, names: &[&str]) -> Ran {
        let args = self.parse(&[&["local", "halt", "--yes"], names].concat())?;
        Ok(Streams::capture(|output| {
            halt::run_observed(self, &args, output, &mut |_| {})
        }))
    }

    /// Request one operation as the broker does for a granted module.
    fn operate(
        self: &Arc<Self>,
        name: &str,
        parameters: &Value,
        secret: Option<&str>,
    ) -> Result<Result<Value, BrokerFailure>, Box<dyn Error>> {
        let root = self.root.path().join("config").into_os_string();
        let operations = local_operations(self, &["ix".into(), "--config-root".into(), root]);
        let provider = operations
            .iter()
            .find(|provider| provider.operation().name.as_str() == name)
            .ok_or("the operation has no provider")?;
        let grant = OperationGrant {
            operation: provider.operation().clone(),
            audience: provider.audience().to_owned(),
            secret: secret.map(ToOwned::to_owned),
        };
        let reply = provider
            .prepare(&JsonObject::try_encode(parameters)?)
            .and_then(|prepared| prepared.start(&grant))
            .and_then(|complete| complete());
        Ok(match reply {
            Ok(reply) => Ok(reply.decode()?),
            Err(failure) => Err(failure),
        })
    }
}

pub(super) fn place(text: &str, needle: &str) -> Result<usize, Box<dyn Error>> {
    text.find(needle)
        .ok_or_else(|| format!("{needle} is missing in:\n{text}").into())
}

#[test]
#[trace("FR-046-AC-7")]
fn a_live_apply_names_each_confirmed_site_file_once() -> Test {
    let fixture = Fixture::new()?;
    let site = fixture.root.path().join("config/values.d");
    fs::create_dir_all(&site)?;
    let first = site.join("first.yaml");
    fixture.checkout("first", &[CONFIG])?;
    let (exit, stdout, stderr) = fixture.up(&["first"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert!(!stdout.contains("Site values:") && !stderr.contains("Site values:"));

    fs::write(&first, "value: overlay-only\n")?;
    let (exit, stdout, stderr) = fixture.up(&["first"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    let lines = stdout
        .lines()
        .filter(|line| line.starts_with("Site values:"))
        .collect::<Vec<_>>();
    assert_eq!(lines, [format!("Site values: {}", first.display())]);
    assert!(!stderr.contains("Site values:"));
    assert!(!stdout.contains("overlay-only") && !stderr.contains("overlay-only"));

    let (exit, stdout, stderr) = fixture.up(&["first", "--json"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stderr}");
    let _: Value = serde_json::from_str(&stdout)?;
    assert!(!stdout.contains("Site values:") && !stderr.contains("Site values:"));
    Ok(())
}

#[test]
#[trace("FR-046-AC-7")]
fn source_children_share_one_site_line_only_when_an_overlay_is_used() -> Test {
    let fixture = Fixture::new()?;
    for name in ["first", "second"] {
        fixture.checkout(name, &[CONFIG])?;
    }
    let umbrella = fixture.root.path().join("dev/suite/helm/suite");
    fs::create_dir_all(&umbrella)?;
    fs::write(
        umbrella.join("Chart.yaml"),
        "apiVersion: v2\nname: suite\nversion: 1.0.0\ndependencies:\n  - name: first\n    version: 1.0.0\n  - name: second\n    version: 1.0.0\n",
    )?;
    fs::write(umbrella.join("values.yaml"), "{}\n")?;
    let directory = fixture.root.path().join("config/values.d");
    fs::create_dir_all(&directory)?;
    let site = directory.join("suite.yaml");
    fs::write(&site, "unselected:\n  value: unused\n")?;
    let (exit, stdout, stderr) = fixture.up(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert!(!stdout.contains("Site values:") && !stderr.contains("Site values:"));
    fs::write(&site, "global:\n  value: common\n")?;
    let (exit, stdout, stderr) = fixture.up(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    let paths = stdout
        .lines()
        .filter(|line| line.starts_with("Site values:"))
        .collect::<Vec<_>>();
    assert_eq!(paths, [format!("Site values: {}", site.display())]);
    assert!(!stderr.contains("Site values:"));
    Ok(())
}

#[test]
#[trace("FR-046-AC-7")]
fn failed_and_unstarted_releases_do_not_claim_site_values() -> Test {
    const HOOK: &str = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: NAME\n  annotations:\n    helm.sh/hook: pre-install\n";
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG, HOOK])?;
    fixture.checkout("second", &[CONFIG])?;
    let site = fixture.root.path().join("config/values.d");
    fs::create_dir_all(&site)?;
    for name in ["first", "second"] {
        fs::write(site.join(format!("{name}.yaml")), "value: overlay\n")?;
    }
    fixture
        .api
        .state()
        .jobs
        .insert("first".to_owned(), "Failed");
    let (exit, stdout, stderr) = fixture.up(&["first", "second"])?;
    assert_eq!(exit?, ExitCode::from(1), "{stdout}{stderr}");
    place(&stdout, "apps/second: unstarted")?;
    place(&stderr, "first: install failed")?;
    assert!(
        !stdout.contains("Site values:") && !stderr.contains("Site values:"),
        "{stdout}{stderr}"
    );
    Ok(())
}

#[test]
#[trace("FR-162-AC-1", "FR-162-AC-3", "FR-107-AC-1")]
fn a_live_deployment_shows_its_phases_and_prints_only_rendered_addresses() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[WORKLOAD, INGRESS])?;
    fixture.checkout("second", &[CONFIG])?;
    let (exit, stdout, stderr) = fixture.up(&["first", "second"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    let order = [
        "first: deployment queued",
        "second: deployment queued",
        "first: secrets running",
        "first: install running",
        "first: readiness done",
        "second: secrets running",
        "second: readiness done",
    ]
    .iter()
    .map(|line| place(&stderr, line))
    .collect::<Result<Vec<_>, _>>()?;
    assert!(order.is_sorted(), "{stderr}");
    // The synthetic cluster has no certificates. The deployment continues with a warning.
    place(&stderr, "The cluster certificates are not verified")?;
    assert_eq!(
        stdout.matches("https://first.example.test").count(),
        1,
        "{stdout}"
    );
    assert_eq!(stdout.matches("http://first.plain.test").count(), 1);
    assert_eq!(stdout.matches("://").count(), 2, "{stdout}");
    place(&stdout, "apps/first: converged")?;

    fixture.api.take_writes();
    let (exit, stdout, stderr) = fixture.up(&["first", "second", "--json"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stderr}");
    let report: Value = serde_json::from_str(&stdout)?;
    for index in 0..2 {
        assert_eq!(
            report.pointer(&format!("/{index}/outcome")),
            Some(&json!("unchanged"))
        );
    }
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-162-AC-9", "FR-065-AC-5")]
fn a_cluster_on_other_ports_is_named_and_its_addresses_carry_them() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[INGRESS])?;
    let inspected = json!([{
        "Id": "a".repeat(64), "Name": "/example-control-plane",
        "Config": {"Labels": {"io.x-k8s.kind.cluster": "example"}},
        "State": {"Running": true}, "Mounts": [],
        "HostConfig": {"PortBindings": {
            "80/tcp": [{"HostIp": "", "HostPort": "8080"}],
            "443/tcp": [{"HostIp": "", "HostPort": "8443"}],
        }},
    }]);
    locked(&fixture.host.replies).push(("-- example-control-plane", inspected.to_string()));
    let (exit, stdout, stderr) = fixture.up(&["first"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    place(&stdout, "https://first.example.test:8443")?;
    place(&stdout, "http://first.plain.test:8080")?;
    place(&stdout, "Cluster: example")?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-3", "FR-111-AC-1", "FR-111-AC-2", "FR-054-AC-3")]
fn a_partial_deployment_fails_names_every_release_and_continues_on_retry() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("second", &[WORKLOAD, INGRESS])?;
    fixture.checkout("third", &[CONFIG])?;
    let names = ["first", "second", "third"];
    fixture.api.state().stalled.insert("second".to_owned());
    let (exit, stdout, stderr) = fixture.up(&names)?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stdout, "apps/first: converged")?;
    place(&stdout, "apps/second: ")?;
    place(&stdout, "apps/third: unstarted")?;
    assert!(!stdout.contains("://"), "{stdout}");
    place(&stderr, "second: readiness failed")?;
    place(&stderr, "third: deployment cancelled")?;
    place(&stderr, "2 of 3 release(s) did not converge")?;

    // The committed releases stay and only the rest is attempted again.
    let (exit, stdout, _) =
        fixture.up(&[&names[..], &["--continue-on-error", "--json"]].concat())?;
    assert_eq!(exit?, ExitCode::from(1));
    let report: Value = serde_json::from_str(&stdout)?;
    let outcomes = report
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("outcome")?.as_str())
        .collect::<Vec<_>>();
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes.first(), Some(&"unchanged"));
    assert_eq!(outcomes.last(), Some(&"converged"));
    Ok(())
}

#[test]
#[trace("FR-162-AC-3")]
fn an_interrupted_deployment_reports_and_exits_as_interrupted() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture
        .host
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (exit, stdout, _) = fixture.up(&["first"])?;
    let error = exit.err().ok_or("the deployment was not interrupted")?;
    assert_eq!(error.exit_code(), ExitCode::from(130));
    assert_eq!(stdout, "");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

fn cataloged(fixture: &mut Fixture, entries: &[&str]) -> Test {
    fixture.registry.archive = umbrella(&[("first", CONFIG), ("second", CONFIG)])?;
    let digest = sha256(&manifest(&fixture.registry.archive));
    let charts = entries
        .iter()
        .map(|entry| chart(entry, &digest))
        .collect::<Result<Vec<_>, _>>()?;
    *locked(&fixture.registry.charts) = charts;
    Ok(())
}

fn resolved(fixture: &Fixture, names: &[&str]) -> Result<(Vec<String>, String), Box<dyn Error>> {
    let args = fixture.parse(&[&["local", "halt"], names].concat())?;
    let selected = Selected::named(&args)?;
    let catalog = fixture.catalog()?;
    let (releases, _, stderr) = Streams::capture(|output| {
        halt::catalog_releases(
            &catalog,
            &fixture.registry,
            &selected,
            names.is_empty(),
            output,
        )
    });
    let line = |release: &HaltTarget| {
        let key = &release.key;
        format!("{}/{}", key.namespace(), key.name().as_str())
    };
    Ok((releases?.iter().map(line).collect(), stderr))
}

#[test]
#[trace("FR-161-AC-1", "FR-161-AC-2", "FR-162-AC-7")]
fn a_halt_selects_each_release_once_in_dependent_order() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(
        &mut fixture,
        &[
            "service/store@1.0.0#system",
            "service/identity@1.0.0#auth",
            "app/suite@1.0.0#apps",
            "service/first@1.0.0#apps",
            "service/extra@1.0.0#custom",
        ],
    )?;
    let (releases, stderr) = resolved(&fixture, &["suite", "first"])?;
    assert_eq!(releases, ["apps/suite", "apps/first", "apps/second"]);
    assert_eq!(stderr, "");
    let (releases, _) = resolved(&fixture, &[])?;
    assert_eq!(
        releases,
        [
            "apps/first",
            "apps/suite",
            "apps/second",
            "auth/identity",
            "system/store",
            "custom/extra",
        ]
    );
    // The recorded catalog and the stored package serve every later selection.
    assert_eq!(fixture.registry.reads(), 1);
    fixture.registry.fail();
    assert_eq!(resolved(&fixture, &["suite"])?.0.len(), 3);
    assert!(resolved(&fixture, &["missing"]).is_err());
    assert_eq!(fixture.registry.reads(), 1);
    fs::remove_dir_all(
        fixture
            .inputs(&fixture.parse(&["local", "list"])?)?
            .roots
            .cache()
            .join("deployments/charts"),
    )?;
    let (releases, stderr) = resolved(&fixture, &["suite"])?;
    assert_eq!(releases, ["apps/suite"]);
    place(&stderr, "Older child releases of suite are not selected")?;
    Ok(())
}

#[test]
#[trace("FR-161-AC-1", "FR-161-AC-3", "FR-161-AC-5", "FR-054-AC-4")]
fn a_halt_removes_the_selected_releases_and_reports_absent_ones() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("other", &[CONFIG])?;
    cataloged(
        &mut fixture,
        &["app/suite@1.0.0#apps", "service/other@1.0.0#apps"],
    )?;
    assert_eq!(fixture.up(&["first", "other"])?.0?, ExitCode::SUCCESS);
    fixture.api.state().insert(
        "/api/v1/namespaces/apps/persistentvolumeclaims/data",
        json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": {"name": "data"}}),
    );

    let (exit, stdout, stderr) = fixture.halt(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    for line in [
        "apps/suite  — absent",
        "apps/first  — removed, release halted",
        "apps/second  — absent",
        "Halted 3 release(s).",
    ] {
        place(&stdout, line)?;
    }
    {
        let state = fixture.api.state();
        assert!(
            state
                .get("/api/v1/namespaces/apps/configmaps/first")
                .is_none()
        );
        assert!(
            state
                .get("/api/v1/namespaces/apps/configmaps/other")
                .is_some()
        );
        assert!(
            state
                .get("/api/v1/namespaces/apps/persistentvolumeclaims/data")
                .is_some()
        );
    }

    let (exit, stdout, _) = fixture.halt(&[])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}");
    place(&stdout, "apps/other  — removed, release halted")?;
    place(&stdout, "Deleted 1 persistent volume claim(s).")?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-13")]
fn mcp_lifecycle_removal_leaves_child_and_neighbor_releases_and_reports_absence() -> Test {
    let mut fixture = Fixture::new()?;
    for service in ["suite", "first", "other"] {
        fixture.checkout(service, &[CONFIG])?;
    }
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    assert_eq!(
        resolved(&fixture, &["suite"])?.0,
        ["apps/suite", "apps/first", "apps/second"]
    );
    let prior_registry_reads = fixture.registry.reads();
    assert_eq!(
        fixture.up(&["suite", "first", "other"])?.0?,
        ExitCode::SUCCESS
    );
    assert_eq!(
        fixture.up(&["suite", "--namespace", "neighbor"])?.0?,
        ExitCode::SUCCESS
    );
    let secret = "/api/v1/namespaces/apps/secrets/sh.helm.release.v1.suite.v1";
    {
        let mut state = fixture.api.state();
        let deployed = state.get(secret).ok_or("release revision not installed")?;
        let pending = with_state(deployed, "pending-upgrade")?;
        state.insert(secret, pending);
    }
    let args = fixture.parse(&[
        "local", "release", "remove", "suite", "-n", "apps", "--json",
    ])?;
    for status in ["removed", "absent"] {
        let (exit, stdout, stderr) =
            Streams::capture(|output| halt::remove_observed(&fixture, &args, output, &mut |_| {}));
        assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
        let value: Value = serde_json::from_str(&stdout)?;
        assert_eq!(value.get("status"), Some(&json!(status)));
    }
    let state = fixture.api.state();
    assert!(
        state
            .get("/api/v1/namespaces/apps/configmaps/suite")
            .is_none()
    );
    for path in [
        "/api/v1/namespaces/apps/configmaps/first",
        "/api/v1/namespaces/apps/configmaps/other",
        "/api/v1/namespaces/neighbor/configmaps/suite",
    ] {
        assert!(state.get(path).is_some(), "{path}");
    }
    assert_eq!(fixture.registry.reads(), prior_registry_reads);
    Ok(())
}

#[test]
#[trace("FR-065-AC-5")]
fn a_halt_names_its_cluster() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    let (exit, stdout, stderr) = fixture.halt(&["first", "--namespace", "apps"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    let row = stdout.lines().find(|line| line.contains("Cluster"));
    assert!(row.is_some_and(|row| row.contains("example")), "{stdout}");
    Ok(())
}

#[test]
#[trace("FR-210-AC-3")]
fn a_failed_halt_prints_the_state_that_remains() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    cataloged(&mut fixture, &["service/first@1.0.0#apps"])?;
    assert_eq!(fixture.up(&["first"])?.0?, ExitCode::SUCCESS);
    // Another writer replaces the owned object just before its deletion.
    let target = "/api/v1/namespaces/apps/configmaps/first";
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if line == format!("DELETE {target}")
            && let Some(object) = state.remove(target)
        {
            state.insert(target, object);
        }
    }));
    let (exit, stdout, _) = fixture.halt(&["first"])?;
    assert_eq!(exit?, ExitCode::from(1), "{stdout}");
    place(
        &stdout,
        "apps/first\n    failed, release unknown (operation_pending): ",
    )?;

    fixture.api.state().interference = None;
    let (exit, stdout, _) = fixture.halt(&["first"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}");
    place(&stdout, "apps/first  — removed, release halted")?;
    Ok(())
}

#[test]
#[trace("FR-161-AC-1", "FR-161-AC-2", "FR-161-AC-6", "FR-065-AC-5")]
fn an_unconfirmed_or_ambiguous_halt_has_no_effect() -> Test {
    let fixture = Fixture::new()?;
    for (route, expected) in [
        (&["all", "first", "--yes"][..], DeployErrorCode::Invalid),
        (&["--from-source", "--yes"], DeployErrorCode::Unavailable),
        (&["all", "--src", "--yes"], DeployErrorCode::Unavailable),
        // The test process has no terminal.
        (&[], DeployErrorCode::Unavailable),
        (&["all"], DeployErrorCode::Unavailable),
        (
            &["all", "--yes", "--namespace", "apps"],
            DeployErrorCode::Invalid,
        ),
    ] {
        for spelling in [&["down"][..], &["local", "halt"]] {
            let args = fixture.parse(&[spelling, route].concat())?;
            let (result, stdout, _) =
                Streams::capture(|output| halt::run_observed(&fixture, &args, output, &mut |_| {}));
            assert!(
                matches!(&result, Err(HostError::Deployment(error)) if error.code() == expected),
                "{route:?}"
            );
            assert_eq!(stdout, "");
        }
    }
    assert_eq!(fixture.reached(), 0);
    let selection = Selection {
        names: vec!["all".to_owned()],
        complete: true,
        releases: vec![HaltTarget {
            key: ReleaseKey::new(
                ix_deploy::ReleaseName::try_new("first")?,
                Namespace::try_new("apps")?,
            ),
            chart: "first".to_owned(),
        }],
    };
    let (confirmed, stdout, stderr) =
        Streams::capture(|output| halt::confirm(&selection, "fixture", output));
    assert!(!confirmed?);
    place(&stdout, "Cluster  fixture")?;
    place(&stdout, "apps/first")?;
    place(&stdout, "1 release(s) will be uninstalled.")?;
    assert!(halt::confirmation_question(1, "fixture").contains("cluster 'fixture'?"));
    place(&stderr, "No releases uninstalled.")?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-4", "FR-162-AC-7")]
fn a_list_groups_filters_and_warns_when_nothing_matches() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(
        &mut fixture,
        &[
            "service/zebra@2.0.0#apps",
            "service/alpha@1.0.0#apps",
            "app/suite@3.0.0#apps",
        ],
    )?;
    if let Some(chart) = locked(&fixture.registry.charts).first_mut() {
        chart.metadata.category = Some("data".to_owned());
        chart.metadata.tags = vec!["store".to_owned()];
    }
    let catalog = fixture.catalog()?;
    let shown = |filters: Filters<'_>| -> Result<String, Box<dyn Error>> {
        let found = catalog.load(&fixture.registry, DiscoveryMode::CacheFirst)?;
        let (exit, stdout, _) =
            Streams::capture(|output| catalog::show(&found, &filters, &[], output));
        assert_eq!(exit?, ExitCode::SUCCESS);
        Ok(stdout)
    };
    let none = || Filters {
        role: None,
        category: None,
        tag: None,
    };
    let all = shown(none())?;
    let order = ["data", "zebra", "alpha", "suite"]
        .iter()
        .map(|name| place(&all, name))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(order.is_sorted(), "{all}");
    place(&all, "3 deployable(s). The catalog is current.")?;
    let services = shown(Filters {
        role: Some(DeployableRole::Service),
        tag: Some("core"),
        ..none()
    })?;
    assert!(services.contains("alpha"));
    assert!(!services.contains("zebra") && !services.contains("suite"));
    let empty = shown(Filters {
        category: Some("data"),
        tag: Some("core"),
        ..none()
    })?;
    place(&empty, "No deployables found.")?;
    // Only the first of these reads reached the registry.
    assert_eq!(fixture.registry.reads(), 1);
    Ok(())
}

#[test]
#[trace("FR-162-AC-10")]
fn the_json_catalog_reports_selected_deployables_without_reading_the_cluster() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(
        &mut fixture,
        &["service/zebra@2.0.0#apps", "app/suite@3.0.0#apps"],
    )?;
    let read = |options: &[&str]| -> Result<Value, Box<dyn Error>> {
        let args = fixture.parse(&[&["local", "catalog", "--json"], options].concat())?;
        let (exit, stdout, stderr) =
            Streams::capture(|output| catalog::list(&fixture, &args, output));
        assert_eq!(exit?, ExitCode::SUCCESS);
        assert!(stderr.is_empty(), "{stderr}");
        Ok(serde_json::from_str(&stdout)?)
    };

    assert_eq!(
        read(&["--role", "app"])?,
        json!({"deployables": [
            {"name": "suite", "version": "3.0.0", "role": "app", "tags": ["core"]}
        ], "servers": []}),
    );
    assert_eq!(
        read(&["--tag", "absent"])?,
        json!({"deployables": [], "servers": []})
    );
    assert_eq!(fixture.registry.reads(), 1);
    assert_eq!(
        read(&["--role", "service", "--refresh"])?,
        json!({"deployables": [
            {"name": "zebra", "version": "2.0.0", "role": "service", "tags": ["core"]}
        ], "servers": []}),
    );
    assert_eq!(fixture.registry.reads(), 2);
    assert_eq!(fixture.reached.load(Ordering::Relaxed), 3);
    Ok(())
}

/// Register a local marketplace of the publisher `acme` that advertises these servers,
/// each as `name` or `name@version`.
fn advertise(fixture: &mut Fixture, source: &str, servers: &[&str]) -> Test {
    let directory = fixture.root.path().join(source);
    fs::create_dir_all(&directory)?;
    let entries = servers
        .iter()
        .map(|server| server.split_once('@').unwrap_or((server, "1.2.0")))
        .map(|(name, version)| {
            json!({
                "name": format!("{name}-kit"),
                "version": version,
                "contributions": ["server"],
                "release": {
                    "artifacts": [{
                        "platform": "linux/x86_64",
                        "digest": format!("sha256:{}", "a".repeat(64)),
                    }],
                    "dependencies": [],
                    "contributions": [{"key": {"kind": "server", "name": name}, "members": []}],
                },
            })
        })
        .collect::<Vec<_>>();
    let index = json!({"schema_version": 1, "publisher": "acme", "entries": entries});
    let path = directory.join("ix-index.json");
    fs::write(&path, index.to_string())?;
    fixture.sources.push(CatalogSource::new(
        CatalogSourceId::try_new(source)?,
        PublisherId::try_new("acme")?,
        SourceLocation::Local {
            path: LocalCatalogPath::try_new(&path)?,
        },
    ));
    Ok(())
}

#[test]
#[trace("FR-092-AC-4", "FR-162-AC-14")]
fn the_catalog_lists_marketplace_servers_beside_the_charts() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@3.0.0#apps"])?;
    advertise(&mut fixture, "tools", &["search"])?;
    let list = |fixture: &Fixture, options: &[&str]| -> Ran {
        let args = fixture.parse(&[&["local", "catalog"], options].concat())?;
        Ok(Streams::capture(|output| {
            catalog::list(fixture, &args, output)
        }))
    };

    let (exit, stdout, _) = list(&fixture, &["--json"])?;
    assert_eq!(exit?, ExitCode::SUCCESS);
    let report: Value = serde_json::from_str(&stdout)?;
    assert_eq!(report.pointer("/deployables/0/name"), Some(&json!("suite")));
    let mut server = report
        .pointer("/servers/0")
        .and_then(Value::as_object)
        .cloned()
        .ok_or("the catalog has no server")?;
    assert!(server.remove("age_seconds").is_some());
    assert_eq!(
        Value::Object(server),
        json!({
            "name": "search", "module": "acme/search-kit", "source": "tools",
            "version": "1.2.0", "origin": "fetched",
        })
    );
    let (exit, stdout, _) = list(&fixture, &[])?;
    assert_eq!(exit?, ExitCode::SUCCESS);
    assert!(place(&stdout, "suite")? < place(&stdout, "acme/search-kit")?);
    place(&stdout, "cached, ")?;
    place(&stdout, "1 marketplace server(s).")?;
    let (_, stdout, _) = list(&fixture, &["--role", "app"])?;
    assert!(!stdout.contains("search-kit"), "{stdout}");

    // An unreadable source keeps the other rows and is no complete result.
    advertise(&mut fixture, "broken", &[])?;
    fs::write(fixture.root.path().join("broken/ix-index.json"), "{")?;
    let (exit, stdout, stderr) = list(&fixture, &[])?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stdout, "acme/search-kit")?;
    place(&stderr, "invalid marketplace index")?;
    Ok(())
}

#[test]
#[trace("FR-092-AC-5")]
fn up_refuses_a_name_that_a_marketplace_server_shares_before_an_effect() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(
        &mut fixture,
        &["service/first@1.0.0#apps", "app/suite@1.0.0#apps"],
    )?;
    advertise(&mut fixture, "tools", &["first", "search@1.1.0", "search"])?;
    let refused = |fixture: &Fixture, name: &str| -> Result<HostError, Box<dyn Error>> {
        let (exit, stdout, _) = fixture.deploy(&[name])?;
        assert_eq!(stdout, "");
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
        Ok(exit.err().ok_or("the deployment was not refused")?)
    };
    let code = |error: &HostError| match error {
        HostError::Discovery(error) => Some(error.code()),
        _ => None,
    };

    let error = refused(&fixture, "first")?;
    assert_eq!(code(&error), Some(DiscoveryErrorCode::Ambiguous));
    place(&error.to_string(), "oci://ghcr.io/")?;
    // Two versions of one server are one server.
    let error = refused(&fixture, "search")?;
    assert_eq!(code(&error), Some(DiscoveryErrorCode::Inactive));
    place(&error.to_string(), "--server acme/search-kit:search")?;
    // A name in neither catalog keeps the refusal of the chart selection.
    assert_eq!(code(&refused(&fixture, "absent")?), None);

    // Two modules with a server of one name leave the choice to the operator.
    advertise(&mut fixture, "other", &["search"])?;
    let index = fixture.root.path().join("other/ix-index.json");
    fs::write(
        &index,
        fs::read_to_string(&index)?.replace("search-kit", "find-kit"),
    )?;
    let error = refused(&fixture, "search")?;
    assert_eq!(code(&error), Some(DiscoveryErrorCode::Ambiguous));

    // A chart that no server shares still deploys.
    let (exit, stdout, stderr) = fixture.deploy(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    fixture.api.take_writes();

    advertise(&mut fixture, "broken", &[])?;
    fs::write(fixture.root.path().join("broken/ix-index.json"), "{")?;
    let error = refused(&fixture, "suite")?;
    assert_eq!(code(&error), Some(DiscoveryErrorCode::IncompleteCatalog));
    place(&error.to_string(), "broken")?;
    Ok(())
}

#[test]
#[trace("FR-092-AC-5", "FR-107-AC-7")]
fn a_private_chart_that_shares_its_name_with_a_server_deploys_by_its_repository() -> Test {
    const SUITE: &str = "oci://ghcr.io/agent-ix/charts/suite";
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    advertise(&mut fixture, "tools", &["suite"])?;
    let refusal = |fixture: &Fixture, options: &[&str]| -> Result<_, Box<dyn Error>> {
        let (exit, _, _) = fixture.deploy(options)?;
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
        match exit {
            Err(HostError::Discovery(error)) => Ok(error.code()),
            other => Err(format!("no discovery refusal: {other:?}").into()),
        }
    };
    assert_eq!(
        refusal(&fixture, &["suite"])?,
        DiscoveryErrorCode::Ambiguous
    );
    // Another failure than a refused access never selects the cataloged pin.
    assert_eq!(
        refusal(&fixture, &[SUITE])?,
        DiscoveryErrorCode::FetchFailed
    );

    fixture.registry.private = true;
    for repository in ["agent-ix/charts/other", "other/charts/suite"] {
        let selected = format!("oci://ghcr.io/{repository}");
        assert_eq!(
            refusal(&fixture, &[&selected])?,
            DiscoveryErrorCode::Authentication
        );
    }
    assert_eq!(
        refusal(&fixture, &[SUITE, "--offline"])?,
        DiscoveryErrorCode::OfflineCacheMiss
    );
    let (exit, stdout, stderr) = fixture.deploy(&[SUITE])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert_ne!(fixture.api.take_writes(), [] as [String; 0]);

    // The stored bytes of the pin serve the same selection without the registry.
    fixture.registry.fail();
    let (exit, stdout, stderr) = fixture.deploy(&[SUITE, "--offline"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    Ok(())
}

#[test]
#[trace("FR-092-AC-5", "FR-186-AC-3")]
fn up_names_the_unpublished_official_catalog_in_one_note() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    let (exit, stdout, stderr) = fixture.deploy(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert!(!stderr.contains("no published index"), "{stderr}");

    fixture.sources.push(CatalogSource::official()?);
    let (exit, stdout, stderr) = fixture.deploy(&["suite", "--offline"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert_eq!(stderr.matches("no published index").count(), 1, "{stderr}");
    Ok(())
}

#[test]
#[trace("FR-162-AC-5", "FR-054-AC-4")]
fn a_refresh_shows_changed_versions_and_keeps_the_former_catalog_on_failure() -> Test {
    let mut fixture = Fixture::new()?;
    let catalog = fixture.catalog()?;
    let refreshed = |fixture: &Fixture| -> Result<String, Box<dyn Error>> {
        let found = catalog.load(&fixture.registry, DiscoveryMode::Refresh)?;
        let (exit, stdout, _) = Streams::capture(|output| catalog::show_changes(&found, output));
        assert_eq!(exit?, ExitCode::SUCCESS);
        Ok(stdout)
    };
    cataloged(&mut fixture, &["service/alpha@1.0.0#apps"])?;
    place(&refreshed(&fixture)?, "service:alpha  — (new) 1.0.0")?;
    place(
        &refreshed(&fixture)?,
        "Registry up to date. 1 deployable(s).",
    )?;
    cataloged(
        &mut fixture,
        &["service/alpha@1.1.0#apps", "app/suite@3.0.0#apps"],
    )?;
    let changed = refreshed(&fixture)?;
    place(&changed, "service:alpha  — 1.0.0 -> 1.1.0")?;
    place(&changed, "app:suite  — (new) 3.0.0")?;
    place(&changed, "Refreshed: 2 chart(s) updated.")?;
    fixture.registry.fail();
    assert!(refreshed(&fixture).is_err());
    let kept = catalog.load(&fixture.registry, DiscoveryMode::Offline)?;
    assert_eq!(kept.charts.len(), 2);
    Ok(())
}

#[test]
#[trace("FR-162-AC-11")]
fn json_refresh_counts_all_deployables_and_reports_version_changes() -> Test {
    let mut fixture = Fixture::new()?;
    let args = fixture.parse(&["local", "refresh", "--json"])?;
    let refresh = |fixture: &Fixture| -> Result<Value, Box<dyn Error>> {
        let (exit, stdout, stderr) = Streams::capture(|output| {
            output.renderer = ix_ui::Renderer::new(
                ix_ui::Capabilities::new(50, true, false, false),
                ix_ui::Theme::Dark,
                None,
            );
            catalog::refresh(fixture, &args, output)
        });
        assert_eq!(exit?, ExitCode::SUCCESS);
        assert!(stderr.is_empty(), "{stderr}");
        Ok(serde_json::from_str(&stdout)?)
    };
    cataloged(
        &mut fixture,
        &["service/alpha@1.0.0#apps", "app/suite@3.0.0#apps"],
    )?;
    assert_eq!(refresh(&fixture)?.get("count"), Some(&json!(2)));
    cataloged(
        &mut fixture,
        &["service/alpha@1.1.0#apps", "app/suite@3.0.0#apps"],
    )?;
    let changed = refresh(&fixture)?;
    assert_eq!(changed.get("count"), Some(&json!(2)));
    let message = changed
        .get("message")
        .and_then(Value::as_str)
        .ok_or("refresh report lacks a message")?;
    assert!(!message.contains('\x1b'));
    place(message, "service:alpha  — 1.0.0 -> 1.1.0")?;
    place(message, "Refreshed: 1 chart(s) updated.")?;
    Ok(())
}

/// Keyring with one stored registry token that counts its reads.
#[derive(Default)]
struct Vault(Cell<usize>);

impl Keyring for &Vault {
    fn probe(&self) -> Result<(), SecretsError> {
        Ok(())
    }

    fn get(&self, _: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        self.0.set(self.0.get() + 1);
        Ok(Some(SecretValue::new("stored")))
    }

    fn status(&self, _: &CredentialAddress) -> Result<Presence, SecretsError> {
        Ok(Presence::Present)
    }

    fn set(&self, _: &CredentialAddress, _: &SecretValue) -> Result<(), SecretsError> {
        Ok(())
    }

    fn delete(&self, _: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        Ok(DeleteStatus::AlreadyAbsent)
    }
}

#[test]
#[trace("FR-162-AC-7")]
fn the_registry_token_comes_from_the_first_set_source() -> Test {
    const NAMES: [&str; 5] = [
        "IX_GHCR_TOKEN",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "GHCR_TOKEN",
        "CR_PAT",
    ];
    let root = TempDir::new()?;
    let vault = Vault::default();
    let resolve = |own: Option<&'static str>, compatible| -> Result<_, Box<dyn Error>> {
        let session = Session::new(
            BackendMode::Keyring,
            &vault,
            AgeStores::new(root.path().to_owned(), None),
            |name: &str| (name == "IX_GHCR_TOKEN").then_some(own?.into()),
        );
        let tokens = RegistryTokens::new(&session, compatible);
        tokens.registry_credential(&GhcrOrganization::try_new("agent-ix")?)?;
        Ok(tokens
            .token()?
            .map(|token| token.expose_secret().to_owned()))
    };
    assert_eq!(resolve(Some("own"), unread)?.as_deref(), Some("own"));
    assert_eq!(
        resolve(None, || Ok(Some(SecretValue::new(" compatible \n"))))?.as_deref(),
        Some("compatible")
    );
    assert_eq!(vault.0.get(), 0);
    assert_eq!(resolve(None, || Ok(None))?.as_deref(), Some("stored"));
    for (index, first) in NAMES.iter().enumerate().skip(1) {
        let set = NAMES.get(index..).ok_or("no names")?;
        let found =
            crate::secrets::compatible_ghcr_value(|name| set.contains(&name).then(|| name.into()))?;
        assert_eq!(found.as_ref().map(SecretValue::expose_secret), Some(*first));
    }
    Ok(())
}

/// A lower source that must not be read while a higher one is set.
fn unread() -> Result<Option<SecretValue>, SecretsError> {
    Err(ix_secrets::SecretsErrorCode::EnvironmentInvalid.into())
}

#[test]
#[trace("FR-113-AC-1", "FR-113-AC-3")]
fn a_chart_secret_comes_from_the_environment_and_is_never_shown() -> Test {
    const SENTINEL: &str = "synthetic-password";
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fs::write(
        fixture.root.path().join("dev/first/ix-local.secrets.yaml"),
        "secrets:\n  - name: first\n    keys:\n      - secretKey: password\n        env: FIRST_PASSWORD\n        prompt: Password\n",
    )?;
    // Without a value or a terminal the plan stops before its first effect.
    let (exit, stdout, stderr) = fixture.up(&["first"])?;
    let error = exit.err().ok_or("the plan was not refused")?;
    assert!(error.to_string().contains("apps/first"), "{error}");
    assert_eq!(stdout, "");
    assert!(!stderr.contains("running"), "{stderr}");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

    fixture.password = Some(SENTINEL);
    let (exit, stdout, stderr) = fixture.up(&["first", "--json"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert!(
        fixture
            .api
            .state()
            .get("/api/v1/namespaces/apps/secrets/first")
            .is_some()
    );
    assert!(!stdout.contains(SENTINEL) && !stderr.contains(SENTINEL));
    Ok(())
}

#[test]
#[trace("FR-129-AC-5", "FR-114-AC-1", "FR-114-AC-2")]
fn a_preview_compares_with_the_recorded_exposure_and_records_nothing() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("second", &[CONFIG])?;
    let preview = |fixture: &Fixture, mode: PreviewMode| {
        let args = fixture.parse(&["local", "up", "first", "second", "--from-source"])?;
        let selected = Streams::capture(|output| Selected::deployment(fixture, &args, output)).0?;
        let inputs = fixture.inputs(&args)?;
        let rows = fixture.connect(|executor, cluster| {
            let bound = cluster.deployment_context()?;
            let plan = inputs.source_plan(&selected, bound.identity().to_string())?;
            let open_api = || Ok(Box::new(fixture.api.clone()) as _);
            previewed(executor, open_api, &fixture.tunnel, &bound, plan, mode)
        });
        Ok::<_, Box<dyn Error>>(rows)
    };
    let values = json!({"ix-service": {"ingress": {"exposeOnTunnel": true}}});
    fixture.tunnel.values.insert("first", values);
    for mode in [PreviewMode::Plan, PreviewMode::Diff, PreviewMode::DryRun] {
        let rows = preview(&fixture, mode)??;
        let marked = rows.iter().map(|row| row.tunnel_values);
        assert_eq!(marked.collect::<Vec<_>>(), [true, false]);
        let calls = std::mem::take(&mut *locked(&fixture.tunnel.calls));
        assert_eq!(calls, ["preview first", "preview second"]);
        let text = describe("example", rows);
        place(&text, "Tunnel: the recorded exposure stays in place")?;
        assert!(!text.contains("exposeOnTunnel"), "{text}");
    }
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    // A route that the deployment would refuse is refused in the preview too.
    fixture.tunnel.failing = Some("preview first");
    let refused = preview(&fixture, PreviewMode::Plan)?;
    assert!(matches!(refused, Err(HostError::Tunnel(_))));
    Ok(())
}

#[test]
#[trace("FR-184-AC-6")]
fn identity_without_a_public_address_names_the_published_port() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("identity", &[CONFIG])?;
    fixture.checkout("other", &[CONFIG])?;
    let args = fixture.parse(&["local", "up", "identity", "other", "--from-source"])?;
    let selected = Streams::capture(|output| Selected::deployment(&fixture, &args, output)).0?;
    let mut inputs = fixture.inputs(&args)?;
    inputs.settings.remove("global.publicBaseUrl");
    let domain = inputs.settings.get("global.internalBaseDomain");
    let expected = format!("http://identity.{}:8080", domain.ok_or("no base domain")?);
    let chosen = HostPorts::resolve(Some("8080"), Some("8443"))?;
    let addresses = |inputs: &Inputs| -> Result<Vec<_>, HostError> {
        let plan = inputs.source_plan(&selected, "example".to_owned())?;
        Ok(["identity", "other"]
            .iter()
            .map(|name| {
                plan.releases()
                    .iter()
                    .find(|release| release.key().name().as_str() == *name)
                    .and_then(|release| release.value_text(&["global", "publicBaseUrl"]))
                    .map(str::to_owned)
            })
            .collect())
    };
    let on_chosen = inputs.on_ports(chosen);
    assert_eq!(addresses(&on_chosen)?, [Some(expected), None]);
    assert_eq!(addresses(&inputs)?, [None, None]);

    // An address of the operator stays, from the settings or from the site values.
    let mut configured = inputs.clone();
    let public = "https://cloud.example.dev".to_owned();
    configured
        .settings
        .insert("global.publicBaseUrl".to_owned(), public.clone());
    assert_eq!(addresses(&configured.on_ports(chosen))?, [None, None]);
    let site = on_chosen.values_root.join("values.d");
    fs::create_dir_all(&site)?;
    fs::write(
        site.join("identity.yaml"),
        format!("global:\n  publicBaseUrl: {public}\n"),
    )?;
    assert_eq!(addresses(&on_chosen)?, [Some(public), None]);
    Ok(())
}

#[test]
#[trace("FR-129-AC-3", "FR-129-AC-4")]
fn a_deployment_carries_and_confirms_only_the_recorded_exposure() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("second", &[CONFIG])?;
    let revisions = |fixture: &Fixture, name: &str| {
        let state = fixture.api.state();
        (1..9)
            .take_while(|number| {
                let secret = format!("sh.helm.release.v1.{name}.v{number}");
                state
                    .get(&format!("/api/v1/namespaces/apps/secrets/{secret}"))
                    .is_some()
            })
            .count()
    };
    let calls = |fixture: &Fixture| std::mem::take(&mut *locked(&fixture.tunnel.calls));
    assert_eq!(fixture.up(&["first", "second"])?.0?, ExitCode::SUCCESS);
    assert_eq!(
        calls(&fixture),
        [
            "prepare first",
            "prepare second",
            "finish first",
            "finish second"
        ]
    );

    // A refused route stops the deployment before Helm and confirms what was prepared.
    fixture.api.take_writes();
    let values = json!({"ix-service": {"ingress": {"exposeOnTunnel": true}}});
    fixture.tunnel.values.insert("first", values);
    fixture.tunnel.failing = Some("prepare second");
    let (exit, stdout, _) = fixture.up(&["first", "second"])?;
    let refused = exit.err().ok_or("the deployment was not refused")?;
    assert!(matches!(refused, HostError::Tunnel(_)), "{refused}");
    assert_eq!(stdout, "");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    assert_eq!(
        calls(&fixture),
        ["prepare first", "prepare second", "finish first"]
    );

    // The exposure values reach only their release and stay part of its intent.
    fixture.tunnel.failing = None;
    for _ in 0..2 {
        assert_eq!(fixture.up(&["first", "second"])?.0?, ExitCode::SUCCESS);
        assert_eq!(revisions(&fixture, "first"), 2);
        assert_eq!(revisions(&fixture, "second"), 1);
    }
    fixture.tunnel.failing = Some("finish first");
    let (exit, stdout, stderr) = fixture.up(&["first"])?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stdout, "apps/first: unchanged")?;
    place(
        &stderr,
        "The tunnel exposure of apps/first is not confirmed",
    )?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-8")]
fn an_exposure_follows_only_a_complete_deployment() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.checkout("second", &[WORKLOAD])?;
    let exposed = |fixture: &Fixture| {
        let calls = std::mem::take(&mut *locked(&fixture.tunnel.calls));
        calls
            .into_iter()
            .filter(|call| call.starts_with("expose"))
            .collect::<Vec<_>>()
    };
    fixture.api.state().stalled.insert("second".to_owned());
    let (exit, stdout, _) = fixture.up(&["first", "second", "--expose"])?;
    assert_eq!(exit?, ExitCode::from(1));
    assert!(!stdout.contains("public.test"));
    assert_eq!(exposed(&fixture), [] as [String; 0]);

    let (exit, stdout, _) = fixture.up(&["first", "--expose"])?;
    assert_eq!(exit?, ExitCode::SUCCESS);
    place(&stdout, "https://first.public.test")?;
    assert_eq!(exposed(&fixture), ["expose first"]);

    fixture.tunnel.failing = Some("expose first");
    let (exit, stdout, stderr) = fixture.up(&["first", "--expose"])?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stdout, "apps/first: unchanged")?;
    place(&stderr, "The release is deployed but not exposed")?;
    Ok(())
}

#[test]
#[trace("FR-162-AC-8", "FR-123-AC-4")]
fn this_distribution_refuses_an_exposure_before_cluster_access() -> Test {
    let fixture = Fixture::new()?;
    for (route, unadmitted) in [
        (&["up", "first", "--expose"][..], true),
        (&["up", "first", "second", "--expose"], true),
        (&["up", "first", "--expose", "--src"], false),
    ] {
        let args = fixture.parse(route)?;
        let (result, stdout, _) =
            Streams::capture(|output| super::run_observed(&fixture, &args, output, &mut |_| {}));
        match result {
            Err(HostError::Tunnel(error)) => {
                assert!(unadmitted);
                assert_eq!(error.code(), ix_tunnel::ErrorCode::Unadmitted);
            }
            Err(HostError::Deployment(error)) => {
                assert!(!unadmitted);
                assert_eq!(error.code(), DeployErrorCode::Invalid);
            }
            other => return Err(format!("unexpected result: {other:?}").into()),
        }
        assert_eq!(stdout, "");
    }
    assert_eq!(fixture.reached(), 0);
    Ok(())
}

#[test]
#[trace(
    "FR-162-AC-1",
    "FR-162-AC-7",
    "FR-107-AC-3",
    "FR-113-AC-3",
    "FR-161-AC-1",
    "FR-054-AC-3"
)]
fn an_image_umbrella_shows_its_children_and_pulls_with_the_stored_token() -> Test {
    const TOKEN: &str = "synthetic-registry-token";
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    let private = WORKLOAD
        .replace(
            "      containers:",
            "      imagePullSecrets:\n        - name: ghcr-creds\n      containers:",
        )
        .replace("image: NAME:1", "image: ghcr.io/agent-ix/NAME:1");
    fixture.registry.archive = umbrella(&[("first", WORKLOAD), ("second", &private)])?;
    let digest = sha256(&manifest(&fixture.registry.archive));
    *locked(&fixture.registry.charts) = vec![chart("app/suite@1.0.0#apps", &digest)?];

    // Without a token the pull Secret has no source, and nothing is written.
    let (exit, _, _) = fixture.deploy(&["suite"])?;
    assert!(matches!(exit, Err(HostError::Deployment(_))));
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

    fixture.token = Some(TOKEN);
    fixture.api.state().stalled.insert("second".to_owned());
    let (exit, stdout, stderr) = fixture.deploy(&["suite"])?;
    assert_eq!(exit?, ExitCode::from(1));
    place(&stderr, "suite/first: readiness done")?;
    place(&stderr, "suite/second: readiness failed")?;
    assert!(
        fixture
            .api
            .state()
            .get("/api/v1/namespaces/apps/secrets/ghcr-creds")
            .is_some()
    );
    assert!(!stdout.contains(TOKEN) && !stderr.contains(TOKEN));
    // The recorded catalog and the stored package served the second plan.
    assert_eq!(fixture.registry.reads(), 1);

    let (exit, stdout, _) = fixture.halt(&["suite"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}");
    place(&stdout, "apps/suite  — removed, release halted")?;
    Ok(())
}

#[test]
#[trace("FR-161-AC-7")]
fn a_halt_finds_a_release_only_in_its_selected_namespace() -> Test {
    let mut fixture = Fixture::new()?;
    for name in ["first", "solo", "other"] {
        fixture.checkout(name, &[CONFIG])?;
    }
    cataloged(
        &mut fixture,
        &["service/first@1.0.0#apps", "app/suite@1.0.0#apps"],
    )?;
    let custom = ["--namespace", "custom"];
    let up = fixture.up(&["first", "solo", "other", "--namespace", "custom"])?;
    assert_eq!(up.0?, ExitCode::SUCCESS);
    let exists = |name: &str| {
        let path = format!("/api/v1/namespaces/custom/configmaps/{name}");
        fixture.api.state().get(&path).is_some()
    };

    let (exit, stdout, _) = fixture.halt(&["first"])?;
    assert_eq!(exit?, ExitCode::SUCCESS);
    place(&stdout, "apps/first  — absent")?;
    assert!(exists("first"));
    let (exit, stdout, _) = fixture.halt(&[&["first"], &custom[..]].concat())?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}");
    place(&stdout, "custom/first  — removed, release halted")?;
    assert!(!exists("first"));

    // The catalog does not name these releases, so only the option tells their namespace.
    let remote = "oci://ghcr.io/agent-ix/charts/other";
    for (name, release) in [("solo", "solo"), (remote, "other")] {
        let error = fixture.halt(&[name])?.0.err().ok_or("no refusal")?;
        assert!(error.to_string().contains("--namespace"), "{error}");
        assert!(exists(release));
        let (exit, stdout, _) = fixture.halt(&[&[name], &custom[..]].concat())?;
        assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}");
        place(
            &stdout,
            &format!("custom/{release}  — removed, release halted"),
        )?;
        assert!(!exists(release));
    }

    // An umbrella keeps its declared namespace, as in a deployment.
    let (exit, stdout, _) = fixture.halt(&[&["suite"], &custom[..]].concat())?;
    assert_eq!(exit?, ExitCode::SUCCESS);
    place(&stdout, "apps/suite  — absent")?;
    Ok(())
}

#[test]
#[trace("FR-163-AC-1")]
fn every_local_operation_has_one_version_and_one_audience() {
    let operations = local_operations(&Arc::new(super::Process::default()), &["ix".into()]);
    let listed = operations
        .iter()
        .map(|provider| {
            assert_eq!(provider.operation().version.get(), 1);
            assert_eq!(provider.audience(), "ix-local");
            provider.operation().name.as_str().to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            "ix.local.list",
            "ix.local.refresh",
            "ix.local.status",
            "ix.local.up",
            "ix.local.halt",
        ]
    );
}

#[test]
#[trace("FR-163-AC-2")]
fn a_refused_operation_reaches_no_system() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    let fixture = Arc::new(fixture);
    let many = vec!["suite"; 65];
    for name in ["ix.local.up", "ix.local.halt"] {
        for parameters in [
            json!({}),
            json!({"services": []}),
            json!({"services": many}),
            json!({"services": ["all"]}),
            json!({"services": ["suite", "--expose"]}),
            json!({"services": ["-y"]}),
            json!({"services": ["oci://ghcr.io/agent-ix/charts/suite"]}),
            json!({"services": ["suite"], "namespace": "Not Valid"}),
            json!({"services": ["suite"], "namespace": "--yes"}),
            json!({"services": ["suite"], "from-source": true}),
        ] {
            assert_eq!(
                fixture.operate(name, &parameters, None)?,
                Err(BrokerFailure::InvalidParameters),
                "{name} {parameters}"
            );
        }
        assert_eq!(
            fixture.operate(name, &json!({"services": ["suite"]}), Some("token"))?,
            Err(BrokerFailure::CapabilityDenied)
        );
    }
    for name in ["ix.local.list", "ix.local.refresh", "ix.local.status"] {
        assert_eq!(
            fixture.operate(name, &json!({"config-root": "/other"}), None)?,
            Err(BrokerFailure::InvalidParameters)
        );
        assert_eq!(
            fixture.operate(name, &json!({}), Some("token"))?,
            Err(BrokerFailure::CapabilityDenied)
        );
    }
    assert_eq!(fixture.reached(), 0);
    Ok(())
}

#[test]
#[trace("FR-163-AC-3")]
fn a_granted_module_deploys_and_halts_with_every_outcome() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    let fixture = Arc::new(fixture);
    let suite = json!({"services": ["suite"]});
    let row =
        |name: &str, outcome: &str| json!({"namespace": "apps", "name": name, "outcome": outcome});
    let exists = || {
        let state = fixture.api.state();
        state
            .get("/api/v1/namespaces/apps/configmaps/first")
            .is_some()
    };
    assert_eq!(
        fixture.operate("ix.local.up", &suite, None)?,
        Ok(json!({"complete": true, "releases": [row("suite", "converged")]}))
    );
    assert!(exists());
    assert_eq!(
        fixture.operate("ix.local.halt", &suite, None)?,
        Ok(json!({
            "complete": true,
            "releases": [row("suite", "removed"), row("first", "absent"), row("second", "absent")],
        }))
    );
    assert!(!exists());
    Ok(())
}

#[test]
#[trace("FR-163-AC-3", "FR-163-AC-5")]
fn an_incomplete_or_failed_operation_never_looks_complete() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["app/suite@1.0.0#apps"])?;
    fixture.registry.archive = umbrella(&[("first", WORKLOAD)])?;
    let digest = sha256(&manifest(&fixture.registry.archive));
    *locked(&fixture.registry.charts) = vec![chart("app/suite@1.0.0#apps", &digest)?];
    fixture.api.state().stalled.insert("first".to_owned());
    let fixture = Arc::new(fixture);
    let reply = fixture
        .operate("ix.local.up", &json!({"services": ["suite"]}), None)?
        .map_err(|failure| format!("{failure:?}"))?;
    assert_eq!(reply.get("complete"), Some(&json!(false)), "{reply}");
    assert_eq!(reply.pointer("/releases/0/name"), Some(&json!("suite")));
    assert_ne!(
        reply.pointer("/releases/0/outcome"),
        Some(&json!("converged"))
    );

    // A failure without a report has a reason for the operator only.
    fixture.registry.fail();
    for (name, parameters) in [
        ("ix.local.refresh", json!({})),
        ("ix.local.up", json!({"services": ["missing"]})),
        ("ix.local.halt", json!({"services": ["missing"]})),
    ] {
        assert_eq!(
            fixture.operate(name, &parameters, None)?,
            Err(BrokerFailure::OperationFailed),
            "{name}"
        );
    }
    Ok(())
}

#[test]
#[trace("FR-163-AC-4", "FR-209-AC-6")]
fn a_read_operation_returns_only_its_listed_fields() -> Test {
    let mut fixture = Fixture::new()?;
    cataloged(&mut fixture, &["service/alpha@1.0.0#apps"])?;
    let mut fixture = Arc::new(fixture);
    assert_eq!(
        fixture.operate("ix.local.list", &json!({}), None)?,
        Ok(json!({"deployables": [
            {"name": "alpha", "role": "service", "version": "1.0.0", "namespace": "apps"},
        ]}))
    );
    cataloged(
        Arc::get_mut(&mut fixture).ok_or("the fixture is shared")?,
        &["service/alpha@1.1.0#apps", "app/suite@3.0.0#apps"],
    )?;
    let refreshed = fixture
        .operate("ix.local.refresh", &json!({}), None)?
        .map_err(|failure| format!("{failure:?}"))?;
    assert_eq!(refreshed.get("deployables"), Some(&json!(2)));
    let mut changes = refreshed
        .get("changes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    changes.sort_by_key(ToString::to_string);
    assert_eq!(
        changes,
        [
            json!({"name": "alpha", "role": "service", "former": "1.0.0", "current": "1.1.0"}),
            json!({"name": "suite", "role": "app", "former": null, "current": "3.0.0"}),
        ]
    );
    assert_eq!(
        fixture.operate("ix.local.status", &json!({}), None)?,
        Ok(json!({
            "nodes": [{"name": "example-control-plane", "control_plane": true, "ready": true}],
            "unhealthy_pods": [
                {"namespace": "apps", "name": "stuck", "phase": "Pending", "restarts": 2},
            ],
        }))
    );
    Ok(())
}

#[test]
#[trace("FR-209-AC-6")]
fn the_status_operation_needs_a_proved_cluster_state() -> Result<(), Box<dyn Error>> {
    let fixture = Arc::new(Fixture::new()?);
    let healthy = ("get pods -A -o json", json!({"items": []}).to_string());
    locked(&fixture.host.replies).push(healthy);
    assert_eq!(
        fixture.operate("ix.local.status", &json!({}), None)?,
        Ok(json!({
            "nodes": [{"name": "example-control-plane", "control_plane": true, "ready": true}],
            "unhealthy_pods": [],
        }))
    );
    for reply in [
        ("get clusters", "neighbor\n".to_owned()),
        ("get pods -A -o json", "{}".to_owned()),
    ] {
        *locked(&fixture.host.replies) = vec![reply];
        assert_eq!(
            fixture.operate("ix.local.status", &json!({}), None)?,
            Err(BrokerFailure::OperationFailed)
        );
    }
    Ok(())
}

/// Trust and activate a standalone linked `development` profile in the user scope.
///
/// Returns the scope and the artifact of its server `api`.
fn install_profile(fixture: &Fixture) -> Result<(InstallScope, ArtifactDigest), Box<dyn Error>> {
    install_profile_with(fixture, None)
}

#[test]
#[trace("FR-19490-AC-3")]
fn a_profile_preview_apply_and_exact_removal_share_the_verified_k3d_authority() -> Test {
    let mut fixture = Fixture::new()?;
    fixture.configure_k3d()?;
    install_profile(&fixture)?;

    let preview_args = fixture.parse(&[
        "local",
        "up",
        "--profile",
        "agent-ix/stack:development",
        "--plan",
        "--json",
    ])?;
    let (preview, preview_json, preview_err) = Streams::capture(|output| {
        super::run_observed(&fixture, &preview_args, output, &mut |_| {})
    });
    assert_eq!(preview?, ExitCode::SUCCESS, "{preview_json}{preview_err}");
    let preview: Value = serde_json::from_str(&preview_json)?;
    let rows = preview.as_array().ok_or("preview must be an array")?;
    for name in ["api", "store"] {
        assert!(
            rows.iter().any(|row| {
                row.pointer("/key/name").and_then(Value::as_str) == Some(name)
                    && row.pointer("/key/namespace").and_then(Value::as_str) == Some("apps")
            }),
            "preview did not bind apps/{name}: {preview_json}"
        );
    }
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    assert!(locked(&fixture.observed_api_contexts).is_empty());

    let apply_args = fixture.parse(&[
        "local",
        "up",
        "--profile",
        "agent-ix/stack:development",
        "--json",
    ])?;
    let (apply, apply_json, apply_err) =
        Streams::capture(|output| super::run_observed(&fixture, &apply_args, output, &mut |_| {}));
    assert_eq!(apply?, ExitCode::SUCCESS, "{apply_json}{apply_err}");
    assert!(apply_json.contains("api"), "{apply_json}");
    let apply_writes = fixture.api.take_writes();
    assert_ne!(apply_writes, [] as [String; 0]);
    let apply_context_count = locked(&fixture.observed_api_contexts).len();
    assert_ne!(apply_context_count, 0);

    let remove_args = fixture.parse(&[
        "local",
        "release",
        "remove",
        "api",
        "--namespace",
        "apps",
        "--json",
    ])?;
    let (remove, remove_json, remove_err) = Streams::capture(|output| {
        super::remove_observed(&fixture, &remove_args, output, &mut |_| {})
    });
    assert_eq!(remove?, ExitCode::SUCCESS, "{remove_json}{remove_err}");
    assert!(
        remove_json.to_ascii_lowercase().contains("removed"),
        "{remove_json}"
    );
    assert!(remove_json.contains("apps/api"), "{remove_json}");
    let removal_writes = fixture.api.take_writes();
    assert!(
        removal_writes.iter().any(|write| {
            write.starts_with("DELETE ")
                && write.contains("/namespaces/apps/secrets/sh.helm.release.v1.api.v1")
        }),
        "release removal did not delete the exact apps/api Helm release record: {removal_writes:?}"
    );
    assert!(locked(&fixture.observed_api_contexts).len() > apply_context_count);

    let authority = "lab|k3d-lab|https://127.0.0.1:41627";
    assert_eq!(
        *locked(&fixture.observed_authorities),
        vec![authority.to_owned(); 3],
    );
    assert!(
        locked(&fixture.observed_api_contexts)
            .iter()
            .all(|context| context == "k3d-lab|https://127.0.0.1:41627"),
        "apply/removal used a different API context: {:?}",
        *locked(&fixture.observed_api_contexts)
    );
    Ok(())
}

fn install_profile_with(
    fixture: &Fixture,
    api: Option<Vec<u8>>,
) -> Result<(InstallScope, ArtifactDigest), Box<dyn Error>> {
    let state = fixture.root.path().join("config");
    fs::create_dir(&state)?;
    let scope = InstallScope::user(&state)?;
    let source = fixture.root.path().join("profile");
    stack::linked_stack(&source, "1.0.0", stack::API_DEFAULTS)?;
    if let Some(bytes) = api {
        let file = source.join("charts/api.tgz");
        fs::remove_file(&file)?;
        fs::write(file, bytes)?;
    }
    let (artifacts, authority) = (LocalArtifacts::new(&[]), AuthorityStore::new(&scope));
    let (admission, reserved) = (
        crate::installed::admission()?,
        crate::routes::reserved_roots(),
    );
    let installer = Installer::new(
        scope.clone(),
        &artifacts,
        &authority,
        Some(&admission),
        &reserved,
        ArtifactLimits::default(),
    )?;
    let candidate = installer.capture_link(&source, &Uninterrupted)?;
    let digest = candidate.digest().clone();
    let lock = admission.link_lock(&scope, &candidate, None)?;
    let plan = installer.plan(lock, true, Some(&candidate))?;
    authority.trust(&plan.requests().collect::<Vec<_>>())?;
    installer.install(
        &plan,
        &plan.authorize(|_| true)?,
        Some(candidate),
        ArtifactAccess::Offline,
        &Uninterrupted,
    )?;
    Ok((scope, digest))
}

fn up_profile(fixture: &Fixture) -> Ran {
    let args = fixture.parse(&["local", "up", "--profile", "agent-ix/stack:development"])?;
    Ok(Streams::capture(|output| {
        super::run_observed(fixture, &args, output, &mut |_| {})
    }))
}

#[test]
#[trace("FR-181-AC-9")]
fn a_profile_whose_trust_ends_after_its_plan_starts_nothing() -> Test {
    let fixture = Fixture::new()?;
    let (scope, digest) = install_profile(&fixture)?;
    let revoked = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&revoked);
    // The first API request follows the plan and precedes the start.
    fixture.api.state().interference = Some(Box::new(move |_, _| {
        if !done.load(Ordering::Relaxed) {
            let revocation = Revocation::Artifact(digest.clone());
            let ended = AuthorityStore::new(&scope).revoke(&revocation).is_ok();
            done.store(ended, Ordering::Relaxed);
        }
    }));
    let (exit, stdout, _) = up_profile(&fixture)?;
    let error = exit.err().ok_or("the deployment was not refused")?;
    assert!(revoked.load(Ordering::Relaxed));
    assert!(error.to_string().contains("not current"), "{error}");
    assert_eq!(stdout, "");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-181-AC-9")]
fn a_started_profile_deployment_completes_before_its_trust_ends() -> Test {
    let fixture = Fixture::new()?;
    let (scope, digest) = install_profile(&fixture)?;
    let ended = Arc::new(AtomicBool::new(false));
    let waited = Arc::new(AtomicBool::new(false));
    let revocation = Arc::new(Mutex::new(None));
    let (signal, blocked, thread) = (
        Arc::clone(&ended),
        Arc::clone(&waited),
        Arc::clone(&revocation),
    );
    fixture.api.state().interference = Some(Box::new(move |line, _| {
        let mut thread = locked(&thread);
        if line.starts_with("GET ") || thread.is_some() {
            return;
        }
        let (scope, digest, signal) = (scope.clone(), digest.clone(), Arc::clone(&signal));
        *thread = Some(std::thread::spawn(move || {
            let result = AuthorityStore::new(&scope).revoke(&Revocation::Artifact(digest));
            signal.store(true, Ordering::SeqCst);
            result.is_ok()
        }));
        // Time in which a revocation without a held lease would end.
        std::thread::sleep(Duration::from_millis(200));
        blocked.store(!ended.load(Ordering::SeqCst), Ordering::SeqCst);
    }));
    let (exit, stdout, stderr) = up_profile(&fixture)?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    place(&stdout, "apps/api: converged")?;
    place(&stdout, "apps/store: converged")?;
    let thread = locked(&revocation).take().ok_or("no write was observed")?;
    assert!(thread.join().is_ok_and(|revoked| revoked));
    assert!(waited.load(Ordering::SeqCst));
    assert!(up_profile(&fixture)?.0.is_err());
    Ok(())
}

#[path = "deployment_tests/managed.rs"]
mod managed;
