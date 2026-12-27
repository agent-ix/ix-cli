// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Disposable kind cluster that interprets the Helm and Kubernetes requests of a tunnel run.
//!
//! Releases render their Ingress hosts with the rules of the `ix-service` chart. No process,
//! network or real credential is involved.

#![allow(dead_code, reason = "each test crate uses its own part of the fixture")]
#![allow(clippy::panic, reason = "an unexpected provider call fails the test")]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ix_cluster::{
    ApiConnection, ApiReadiness, Cluster, ClusterIdentity, CommandRequest, CommandResult, Context,
    Environment, Error, ErrorCode, Executor, Program, Target,
};
use ix_secrets::SecretValue;
use ix_tunnel::{
    AdmittedChart, Authority, ChartOrigin, ConnectorChart, Hostname, InstalledRelease, Route,
    RoutingAdmission, SecretIdentity,
};
use serde_json::{Value, json};

pub(crate) mod helm;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A value inside every application release that must never leave the cluster fixture.
pub(crate) const APP_SENTINEL: &str = "app-credential-sentinel";
/// Tunnel token used by the connector tests.
pub(crate) const TOKEN_SENTINEL: &str = "tunnel-token-sentinel";
/// Replacement tunnel token used by the reviewed-chart check.
pub(crate) const ROTATED_TOKEN_SENTINEL: &str = "rotated-tunnel-token-sentinel";
/// Registry credential used by the connector tests.
pub(crate) const REGISTRY_SENTINEL: &str = "registry-credential-sentinel";
/// Installed chart of every application release.
pub(crate) const APP_CHART: &str = "ix-app-1.2.3";
/// Admitted connector chart.
pub(crate) const CONNECTOR_CHART: &str = "cloudflared-0.12.0";

#[derive(Clone, Debug)]
pub(crate) struct Release {
    pub(crate) chart: String,
    pub(crate) status: String,
    pub(crate) revision: u64,
    pub(crate) values: Value,
    /// The last deployed revision below a failed one. Helm reuses its values.
    pub(crate) deployed: Option<Box<Release>>,
    /// Whether the objects of a failed revision reached the cluster.
    pub(crate) applied: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Secret {
    pub(crate) uid: String,
    pub(crate) version: u64,
    pub(crate) metadata: Value,
    pub(crate) token: String,
}

/// One recorded provider call with everything that left the process.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Call {
    pub(crate) program: Program,
    pub(crate) args: Vec<String>,
    pub(crate) input: String,
    pub(crate) values: Option<Value>,
}

impl Call {
    pub(crate) fn line(&self) -> String {
        self.args.join(" ")
    }

    fn is_write(&self) -> bool {
        if self.args.iter().any(|arg| arg == "--dry-run=server") {
            return false;
        }
        let verb = self.args.first().map(String::as_str);
        match self.program {
            Program::Helm => matches!(verb, Some("upgrade" | "uninstall" | "install" | "rollback")),
            Program::Kubectl => !matches!(verb, Some("get" | "config")),
            Program::Docker => matches!(verb, Some("start" | "stop")),
            Program::Kind => !matches!(verb, Some("get")),
            Program::Make | Program::Browser => true,
        }
    }
}

/// How the next application upgrade behaves.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum HelmFault {
    #[default]
    None,
    /// Helm fails before it changes anything.
    Refused,
    /// The cluster rejects the change, and Helm stores a failed revision.
    Rejected,
    /// The Ingress changes before the cluster rejects a later object.
    RejectedLate,
    /// Helm applies the change and its reply is lost.
    LostReply,
    /// Helm stores the values, but only the toggle and domain reach the cluster.
    Partial,
    /// The operator interrupts after Helm applied the change.
    Interrupted,
}

/// How a read of the named resource answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadFault {
    Denied,
    Malformed,
}

/// What the connector chart renders.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ChartRender {
    #[default]
    SecretReference,
    LiteralSecret,
    LiteralVariable,
    Refused,
    /// No forwarding configuration at all.
    Unconfigured,
    /// Every host reaches the ingress.
    CatchAll,
    /// One more host than approved.
    ExtraHost,
    /// One host fewer than approved.
    MissingHost,
    /// The incoming `Host` is replaced.
    HostRewrite,
    /// Only one path of the host is forwarded.
    PathRule,
}

/// Rollout progress of the connector Deployment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RolloutState {
    #[default]
    Ready,
    /// Running containers without available replicas.
    Stuck,
    Failed,
    /// Ready replicas of an earlier generation only.
    Stale,
}

pub(crate) struct Fixture {
    pub(crate) kind: String,
    pub(crate) node: RefCell<String>,
    pub(crate) running: Cell<bool>,
    /// Name of the operator's current context for the cluster, when it is an alias.
    pub(crate) alias: RefCell<Option<String>>,
    pub(crate) releases: RefCell<BTreeMap<(String, String), Release>>,
    pub(crate) foreign_ingresses: RefCell<Vec<Value>>,
    pub(crate) secrets: RefCell<BTreeMap<String, Secret>>,
    pub(crate) namespaces: RefCell<BTreeSet<String>>,
    pub(crate) connector: RefCell<Option<Value>>,
    pub(crate) connector_config: RefCell<Option<Value>>,
    pub(crate) connector_helm: Option<helm::LocalHelm>,
    pub(crate) workloads: RefCell<Vec<Value>>,
    pub(crate) render: Cell<ChartRender>,
    pub(crate) rollout: Cell<RolloutState>,
    pub(crate) helm_fault: Cell<HelmFault>,
    /// The releases hold other templates than the published charts of the same version.
    pub(crate) built_from_source: Cell<bool>,
    pub(crate) read_faults: RefCell<BTreeMap<&'static str, ReadFault>>,
    /// Directory that becomes read-only once the next Helm write is applied.
    pub(crate) seal_after_helm: RefCell<Option<PathBuf>>,
    /// Runs before a credential Secret is deleted.
    pub(crate) replace_secret_on_delete: Cell<bool>,
    pub(crate) calls: RefCell<Vec<Call>>,
    next_version: Cell<u64>,
    partial: Cell<bool>,
    interrupted: Cell<bool>,
    started: Instant,
    paused: Cell<Duration>,
}

/// The rendered objects of an application release.
fn manifest(built_from_source: bool) -> String {
    format!(
        "---\n# Source: ix-app/templates/service.yaml\nkind: Service\nlocal: {built_from_source}\n"
    )
}

fn reply(code: i32, stdout: impl Into<Vec<u8>>) -> CommandResult {
    CommandResult {
        code: Some(code),
        stdout: stdout.into(),
        stderr: Vec::new(),
    }
}

fn merge(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                merge(base.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (base, overlay) => *base = overlay.clone(),
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// Values of an `ix-service` section with chart defaults.
pub(crate) fn service(fullname: &str) -> Value {
    json!({
        "fullnameOverride": fullname,
        "ingress": {
            "enabled": true,
            "host": "",
            "exposeExtraHosts": false,
            "exposeOnTunnel": false,
            "extraHosts": [],
        },
    })
}

fn global() -> Value {
    json!({
        "internalBaseDomain": "dev.ix",
        "extraBaseDomains": [],
        "tunnelBaseDomains": [],
        "publicBaseUrl": "",
    })
}

impl Release {
    /// A single service, whose full name is the release name.
    pub(crate) fn service() -> Self {
        Self::with(json!({
            "global": global(),
            "credentials": { "database": APP_SENTINEL },
            "ix-service": service(""),
        }))
    }

    /// An umbrella with a `web` entry and an `api` sibling.
    pub(crate) fn umbrella() -> Self {
        Self::with(json!({
            "global": global(),
            "credentials": { "database": APP_SENTINEL },
            "web": { "ix-service": service("portal-web") },
            "api": { "ix-service": service("portal-api") },
            "postgres": { "enabled": true },
        }))
    }

    fn with(values: Value) -> Self {
        Self {
            chart: APP_CHART.to_owned(),
            status: "deployed".to_owned(),
            revision: 1,
            values,
            deployed: None,
            applied: true,
        }
    }

    /// The revision that `helm upgrade --reuse-values` starts from.
    pub(crate) fn reused(&self) -> &Self {
        self.deployed.as_deref().unwrap_or(self)
    }

    /// The revision whose objects the cluster serves.
    fn served(&self) -> &Self {
        if self.applied { self } else { self.reused() }
    }

    /// A failed upgrade to `next` on top of this deployed release.
    #[must_use]
    pub(crate) fn failed(self, next: Self, applied: bool) -> Self {
        Self {
            status: "failed".to_owned(),
            revision: self.revision + 1,
            applied,
            deployed: Some(Box::new(self)),
            ..next
        }
    }

    /// Set one value by JSON pointer.
    #[must_use]
    pub(crate) fn set(mut self, pointer: &str, value: Value) -> Self {
        if let Some(slot) = self.values.pointer_mut(pointer) {
            *slot = value;
        }
        self
    }

    pub(crate) fn value(&self, pointer: &str) -> Value {
        self.values.pointer(pointer).cloned().unwrap_or_default()
    }

    /// Hosts by Ingress name, by the rules of the `ix-service` templates.
    pub(crate) fn hosts(&self, release: &str) -> BTreeMap<String, Vec<String>> {
        let sections = self.values.as_object().into_iter().flatten();
        let services = sections.filter_map(|(name, section)| {
            if name == "ix-service" {
                Some(section)
            } else {
                section.get("ix-service")
            }
        });
        let global = |key: &str| self.values.pointer(&format!("/global/{key}"));
        let mut rendered = BTreeMap::new();
        for service in services {
            let text = |pointer: &str| {
                service
                    .pointer(pointer)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
            };
            let on =
                |pointer: &str| service.pointer(pointer).and_then(Value::as_bool) == Some(true);
            if !on("/ingress/enabled") {
                continue;
            }
            let name = text("/fullnameOverride").unwrap_or(release).to_owned();
            let internal = global("internalBaseDomain")
                .and_then(Value::as_str)
                .unwrap_or("ix");
            let mut hosts = vec![
                text("/ingress/host").map_or_else(|| format!("{name}.{internal}"), str::to_owned),
            ];
            let mut fan = |enabled: bool, key: &str| {
                if enabled {
                    hosts.extend(
                        strings(global(key))
                            .iter()
                            .map(|domain| format!("{name}.{domain}")),
                    );
                }
            };
            fan(on("/ingress/exposeExtraHosts"), "extraBaseDomains");
            let toggle = service.pointer("/ingress/exposeOnTunnel");
            let toggle = toggle.is_some_and(|value| {
                ![json!(false), json!(""), json!(0), Value::Null].contains(value)
            });
            fan(toggle, "tunnelBaseDomains");
            hosts.extend(strings(service.pointer("/ingress/extraHosts")));
            rendered.insert(name, hosts);
        }
        rendered
    }
}

/// An Ingress that no Helm release owns.
pub(crate) fn foreign_ingress(name: &str, host: Option<&str>) -> Value {
    let rule = match host {
        Some(host) => json!({ "host": host }),
        None => json!({ "http": { "paths": [] } }),
    };
    json!({
        "metadata": { "name": name, "namespace": "other" },
        "spec": { "rules": [rule] },
    })
}

impl Fixture {
    pub(crate) fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            node: RefCell::new("a".repeat(64)),
            running: Cell::new(true),
            alias: RefCell::default(),
            releases: RefCell::default(),
            foreign_ingresses: RefCell::default(),
            secrets: RefCell::default(),
            namespaces: RefCell::default(),
            connector: RefCell::default(),
            connector_config: RefCell::default(),
            connector_helm: None,
            workloads: RefCell::default(),
            render: Cell::default(),
            rollout: Cell::default(),
            helm_fault: Cell::default(),
            built_from_source: Cell::default(),
            read_faults: RefCell::default(),
            seal_after_helm: RefCell::default(),
            replace_secret_on_delete: Cell::new(false),
            calls: RefCell::default(),
            next_version: Cell::new(100),
            partial: Cell::new(false),
            interrupted: Cell::new(false),
            started: Instant::now(),
            paused: Cell::new(Duration::ZERO),
        }
    }

    pub(crate) fn install(&self, namespace: &str, name: &str, release: Release) {
        self.releases
            .borrow_mut()
            .insert((namespace.to_owned(), name.to_owned()), release);
    }

    pub(crate) fn uninstall(&self, namespace: &str, name: &str) {
        self.releases
            .borrow_mut()
            .remove(&(namespace.to_owned(), name.to_owned()));
    }

    pub(crate) fn release(&self, namespace: &str, name: &str) -> Option<Release> {
        self.releases
            .borrow()
            .get(&(namespace.to_owned(), name.to_owned()))
            .cloned()
    }

    /// Hosts that the cluster serves for one Ingress of a release.
    pub(crate) fn hosts(&self, namespace: &str, release: &str, ingress: &str) -> Vec<String> {
        self.release(namespace, release)
            .and_then(|found| found.served().hosts(release).remove(ingress))
            .unwrap_or_default()
    }

    /// Return a release to its last deployed revision, as `helm rollback` does.
    pub(crate) fn roll_back(&self, namespace: &str, name: &str) {
        if let Some(release) = self.release(namespace, name)
            && let Some(deployed) = release.deployed
        {
            let revision = release.revision + 1;
            self.install(
                namespace,
                name,
                Release {
                    revision,
                    ..*deployed
                },
            );
        }
    }

    /// Replace the cluster by a new one of the same name.
    pub(crate) fn recreate(&self) {
        *self.node.borrow_mut() = "c".repeat(64);
        self.releases.borrow_mut().clear();
    }

    pub(crate) fn bind<'a>(&'a self, lock_root: &'a Path) -> Result<Cluster<'a, Self>, Error> {
        Cluster::connect(
            self,
            Target::try_new(Some(OsStr::new(&self.kind)))?,
            Environment {
                docker_context: None,
                docker_host: Some(OsStr::new("unix:///unreachable-fixture.sock")),
                kubeconfig: None,
                lock_root,
            },
        )
    }

    /// Every changing provider call, in order.
    pub(crate) fn writes(&self) -> Vec<Call> {
        self.calls
            .borrow()
            .iter()
            .filter(|call| call.is_write())
            .cloned()
            .collect()
    }

    pub(crate) fn write_lines(&self) -> Vec<String> {
        self.writes().iter().map(Call::line).collect()
    }

    /// Forget the calls so far and any injected interruption.
    pub(crate) fn reset_calls(&self) {
        self.calls.borrow_mut().clear();
        self.interrupted.set(false);
    }

    pub(crate) fn fail_read(&self, resource: &'static str, fault: ReadFault) {
        self.read_faults.borrow_mut().insert(resource, fault);
    }

    pub(crate) fn clear_faults(&self) {
        self.read_faults.borrow_mut().clear();
        self.helm_fault.set(HelmFault::None);
    }

    pub(crate) fn paused(&self) -> Duration {
        self.paused.get()
    }

    fn version(&self) -> u64 {
        let version = self.next_version.get();
        self.next_version.set(version + 1);
        version
    }

    fn context_name(&self) -> String {
        self.alias
            .borrow()
            .clone()
            .unwrap_or_else(|| format!("kind-{}", self.kind))
    }

    fn client_config(&self, context: &str) -> Value {
        json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [{"name": self.kind, "cluster": {
                "server": "https://127.0.0.1:54321", "certificate-authority-data": "VEFSR0VU",
            }}],
            "contexts": [{"name": context, "context": {"cluster": self.kind, "user": "admin"}}],
            "users": [{"name": "admin", "user": {"token": "synthetic-token"}}],
            "current-context": context,
        })
    }

    fn docker(&self, args: &[&str]) -> Option<CommandResult> {
        Some(match args {
            ["info", ..] => reply(0, "fixture-daemon"),
            ["inspect", ..] => reply(
                0,
                json!([{
                    "Id": *self.node.borrow(),
                    "Name": format!("/{}-control-plane", self.kind),
                    "Config": {"Labels": {"io.x-k8s.kind.cluster": self.kind}},
                    "State": {"Running": self.running.get()},
                }])
                .to_string(),
            ),
            ["start", ..] => {
                self.running.set(true);
                reply(0, "")
            }
            ["stop", ..] => {
                self.running.set(false);
                reply(0, "")
            }
            _ => return None,
        })
    }

    fn kind(&self, args: &[&str]) -> Option<CommandResult> {
        Some(match args {
            ["get", "clusters"] => reply(0, format!("{}\n", self.kind)),
            ["get", "nodes", ..] => reply(0, format!("{}-control-plane\n", self.kind)),
            ["get", "kubeconfig", ..] => reply(
                0,
                self.client_config(&format!("kind-{}", self.kind))
                    .to_string(),
            ),
            _ => return None,
        })
    }

    fn helm(&self, args: &[&str], values: Option<&Value>) -> Result<Option<CommandResult>, Error> {
        Ok(Some(match args {
            ["list", ..] => reply(
                0,
                Value::Array(
                    self.releases
                        .borrow()
                        .iter()
                        .map(|((namespace, name), release)| {
                            json!({
                                "name": name,
                                "namespace": namespace,
                                "revision": release.revision.to_string(),
                                "updated": "2026-01-01 00:00:00 +0000 UTC",
                                "status": release.status,
                                "chart": release.chart,
                                "app_version": "",
                            })
                        })
                        .collect(),
                )
                .to_string(),
            ),
            [
                "get",
                "values",
                "--all",
                "--output",
                "json",
                "--revision",
                revision,
                "--namespace",
                namespace,
                name,
            ] => {
                let release = self.release(namespace, name);
                let found = release
                    .iter()
                    .flat_map(|release| [release, release.reused()])
                    .find(|release| release.revision.to_string() == *revision);
                match found {
                    Some(release) => reply(0, release.values.to_string()),
                    None => reply(1, ""),
                }
            }
            [
                "history",
                name,
                "--namespace",
                namespace,
                "--output",
                "json",
            ] => self.history(namespace, name),
            ["get", "manifest", _, "--revision", _, "--namespace", _] => {
                reply(0, manifest(self.built_from_source.get()))
            }
            [
                "upgrade",
                _,
                chart,
                "--namespace",
                _,
                "--reuse-values",
                "--dry-run=server",
                "--output",
                "json",
            ] => {
                assert!(Path::new(chart).is_absolute(), "unverified chart {chart}");
                reply(0, json!({ "manifest": manifest(false) }).to_string())
            }
            ["template", "cloudflared", ..] => match &self.connector_helm {
                Some(helm) => helm.template(args)?,
                None => self.render_connector(values),
            },
            ["upgrade", "--install", "cloudflared", ..] => self.install_connector(args, values)?,
            [
                "upgrade",
                name,
                chart,
                "--namespace",
                namespace,
                "--reuse-values",
                ..,
            ] => {
                assert!(Path::new(chart).is_absolute(), "unverified chart {chart}");
                return self.upgrade(namespace, name, values).map(Some);
            }
            ["uninstall", "cloudflared", "--namespace", "platform", ..] => {
                self.uninstall("platform", "cloudflared");
                *self.connector.borrow_mut() = None;
                *self.connector_config.borrow_mut() = None;
                if self.helm_fault.replace(HelmFault::None) == HelmFault::Interrupted {
                    self.interrupted.set(true);
                }
                reply(0, "")
            }
            _ => return Ok(None),
        }))
    }

    fn install_connector(
        &self,
        args: &[&str],
        values: Option<&Value>,
    ) -> Result<CommandResult, Error> {
        let revision = self
            .release("platform", "cloudflared")
            .map_or(1, |release| release.revision + 1);
        let mut deployment = if let Some(helm) = &self.connector_helm {
            let [
                "upgrade",
                "--install",
                "cloudflared",
                chart,
                "--namespace",
                "platform",
                "--reset-values",
                "--values",
                values_file,
            ] = args
            else {
                return Err(Error::new(
                    ErrorCode::Provider,
                    "Unexpected connector install.",
                ));
            };
            let rendered = helm.render(chart, values_file, revision > 1)?;
            if rendered.code != Some(0) {
                return Ok(rendered);
            }
            let (deployment, config) = helm::connector_objects(&rendered.stdout)?;
            *self.connector_config.borrow_mut() = Some(config);
            deployment
        } else {
            connector_deployment(values)
        };
        self.install(
            "platform",
            "cloudflared",
            Release {
                chart: self
                    .connector_helm
                    .as_ref()
                    .map_or_else(|| CONNECTOR_CHART.to_owned(), |helm| helm.label.clone()),
                status: "deployed".to_owned(),
                revision,
                values: values.cloned().unwrap_or_default(),
                deployed: None,
                applied: true,
            },
        );
        let rotation = self
            .connector
            .borrow()
            .as_ref()
            .and_then(|found| {
                found.pointer("/spec/template/metadata/annotations/org.agent-ix.tunnel.rotation")
            })
            .cloned();
        if let Some(rotation) = rotation {
            merge(
                &mut deployment,
                &json!({"spec": {"template": {"metadata": {
                    "annotations": {"org.agent-ix.tunnel.rotation": rotation},
                }}}}),
            );
        }
        *self.connector.borrow_mut() = Some(deployment);
        Ok(reply(0, ""))
    }

    fn history(&self, namespace: &str, name: &str) -> CommandResult {
        let Some(release) = self.release(namespace, name) else {
            return reply(1, "");
        };
        let revisions: Vec<_> = release
            .deployed
            .iter()
            .map(AsRef::as_ref)
            .chain([&release])
            .map(|release| {
                json!({
                    "revision": release.revision,
                    "updated": "2026-01-01T00:00:00Z",
                    "status": release.status,
                    "chart": release.chart,
                    "app_version": "",
                    "description": "",
                })
            })
            .collect();
        reply(0, Value::Array(revisions).to_string())
    }

    fn upgrade(
        &self,
        namespace: &str,
        name: &str,
        overlay: Option<&Value>,
    ) -> Result<CommandResult, Error> {
        let fault = self.helm_fault.replace(HelmFault::None);
        let mut releases = self.releases.borrow_mut();
        let release = releases.get_mut(&(namespace.to_owned(), name.to_owned()));
        let (Some(release), Some(overlay)) = (release, overlay) else {
            return Ok(reply(1, ""));
        };
        if fault == HelmFault::Refused {
            return Ok(reply(1, ""));
        }
        let mut next = Release {
            revision: release.revision + 1,
            ..release.reused().clone()
        };
        merge(&mut next.values, overlay);
        if matches!(fault, HelmFault::Rejected | HelmFault::RejectedLate) {
            "failed".clone_into(&mut next.status);
            next.applied = fault == HelmFault::RejectedLate;
            next.deployed = Some(Box::new(release.reused().clone()));
            *release = next;
            return Ok(reply(1, ""));
        }
        *release = next;
        self.partial.set(fault == HelmFault::Partial);
        if let Some(directory) = self.seal_after_helm.borrow_mut().take() {
            seal(&directory, true);
        }
        match fault {
            HelmFault::LostReply => Err(Error::new(ErrorCode::Timeout, "Synthetic Helm timeout.")),
            HelmFault::Interrupted => {
                self.interrupted.set(true);
                Ok(reply(0, ""))
            }
            _ => Ok(reply(0, "")),
        }
    }

    fn render_connector(&self, values: Option<&Value>) -> CommandResult {
        let mut documents = vec![json!({
            "apiVersion": "v1", "kind": "ServiceAccount", "metadata": {"name": "cloudflared"},
        })];
        let mut deployment = connector_deployment(values);
        match self.render.get() {
            ChartRender::LiteralSecret => documents.push(json!({
                "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "cloudflared"},
            })),
            ChartRender::LiteralVariable => {
                if let Some(env) = deployment.pointer_mut("/spec/template/spec/containers/0/env") {
                    *env = json!([{ "name": "TUNNEL_TOKEN", "value": "" }]);
                }
            }
            ChartRender::Refused => return reply(1, ""),
            _ => {}
        }
        if let Some(rules) = self.forwarding_rules(values) {
            documents.push(json!({
                "apiVersion": "v1", "kind": "ConfigMap",
                "metadata": {"name": "cloudflared-config"},
                "data": {"config.yaml": json!({"no-autoupdate": true, "ingress": rules}).to_string()},
            }));
        }
        documents.push(deployment);
        let text: Vec<_> = documents.iter().map(Value::to_string).collect();
        reply(0, text.join("\n---\n"))
    }

    /// Ingress rules of the rendered cloudflared configuration.
    fn forwarding_rules(&self, values: Option<&Value>) -> Option<Vec<Value>> {
        let service = "https://ingress.example.svc:443";
        let mut rules: Vec<_> = strings(values.and_then(|values| values.pointer("/routing/hosts")))
            .iter()
            .map(|host| {
                json!({
                    "hostname": host, "service": service,
                    "originRequest": {"noTLSVerify": true, "httpHostHeader": ""},
                })
            })
            .collect();
        let mut last = json!({ "service": "http_status:404" });
        match self.render.get() {
            ChartRender::Unconfigured => return None,
            ChartRender::CatchAll => last = json!({ "service": service }),
            ChartRender::ExtraHost => {
                rules.push(json!({ "hostname": "extra.example.dev", "service": service }));
            }
            ChartRender::MissingHost => {
                rules.pop();
            }
            ChartRender::HostRewrite => {
                for rule in &mut rules {
                    merge(
                        rule,
                        &json!({"originRequest": {"httpHostHeader": "a.example.dev"}}),
                    );
                }
            }
            ChartRender::PathRule => {
                for rule in &mut rules {
                    merge(rule, &json!({"path": "/docs"}));
                }
            }
            _ => {}
        }
        rules.push(last);
        Some(rules)
    }

    fn ingresses(&self) -> Vec<Value> {
        let releases = self.releases.borrow();
        let owned = releases.iter().flat_map(|((namespace, name), release)| {
            release
                .served()
                .hosts(name)
                .into_iter()
                .map(move |(ingress, mut hosts)| {
                    if self.partial.get() {
                        hosts.truncate(1);
                    }
                    json!({
                        "metadata": {
                            "name": ingress,
                            "namespace": namespace,
                            "annotations": {
                                "meta.helm.sh/release-name": name,
                                "meta.helm.sh/release-namespace": namespace,
                            },
                        },
                        "spec": {
                            "rules": hosts
                                .iter()
                                .map(|host| json!({ "host": host }))
                                .collect::<Vec<_>>(),
                        },
                    })
                })
        });
        owned
            .chain(self.foreign_ingresses.borrow().iter().cloned())
            .collect()
    }

    fn deployment(&self) -> Option<Value> {
        let mut deployment = self.connector.borrow().clone()?;
        let status = match self.rollout.get() {
            RolloutState::Ready => json!({
                "observedGeneration": 1, "replicas": 1, "updatedReplicas": 1,
                "availableReplicas": 1,
            }),
            RolloutState::Stuck => json!({
                "observedGeneration": 1, "replicas": 1, "updatedReplicas": 1,
                "conditions": [{"type": "Progressing", "status": "True"}],
            }),
            RolloutState::Failed => json!({
                "observedGeneration": 1, "replicas": 1, "updatedReplicas": 1,
                "conditions": [{
                    "type": "Progressing", "status": "False",
                    "reason": "ProgressDeadlineExceeded",
                }],
            }),
            RolloutState::Stale => json!({
                "observedGeneration": 0, "replicas": 1, "updatedReplicas": 1,
                "availableReplicas": 1,
            }),
        };
        if let Some(object) = deployment.as_object_mut() {
            object.insert("status".to_owned(), status);
        }
        Some(deployment)
    }

    fn kubectl(&self, args: &[&str], input: &str) -> Option<CommandResult> {
        if let ["get", resource, ..] = args {
            let fault = self
                .read_faults
                .borrow()
                .iter()
                .find(|(name, _)| resource.starts_with(**name))
                .map(|(_, fault)| *fault);
            match fault {
                Some(ReadFault::Denied) => return Some(reply(1, "")),
                Some(ReadFault::Malformed) => return Some(reply(0, "{\"items\": 7")),
                None => {}
            }
        }
        Some(match args {
            ["config", "view", ..] => {
                reply(0, self.client_config(&self.context_name()).to_string())
            }
            ["get", "ingresses.networking.k8s.io", ..] => {
                reply(0, json!({ "items": self.ingresses() }).to_string())
            }
            ["get", "deployments.apps", "cloudflared", ..] => reply(
                0,
                self.deployment()
                    .map_or_else(String::new, |value| value.to_string()),
            ),
            ["get", "namespace", name, ..] => reply(
                0,
                if self.namespaces.borrow().contains(*name) {
                    format!("namespace/{name}\n")
                } else {
                    String::new()
                },
            ),
            ["create", "namespace", name] => {
                self.namespaces.borrow_mut().insert((*name).to_owned());
                reply(0, "")
            }
            ["get", "secret", name, .., "jsonpath={.metadata}"] => reply(
                0,
                self.secrets
                    .borrow()
                    .get(*name)
                    .map_or_else(String::new, |secret| secret.metadata.to_string()),
            ),
            ["get", "secret", name, .., "jsonpath={.data.token}"] => {
                match self.secrets.borrow().get(*name) {
                    Some(secret) => reply(0, secret.token.clone()),
                    None => reply(1, ""),
                }
            }
            [verb @ ("create" | "replace"), "--filename", "-"] => self.put_secret(verb, input)?,
            ["get", list, "--namespace", "platform", "--output", "json"] if list.contains(',') => {
                let mut items = self.workloads.borrow().clone();
                items.extend(self.deployment());
                reply(0, json!({ "items": items }).to_string())
            }
            ["delete", "--raw", path, "--filename", "-"] => self.delete_secret(path, input)?,
            [
                "patch",
                "deployments.apps",
                "cloudflared",
                ..,
                "--patch",
                patch,
            ] => {
                let mut patch: Value = serde_json::from_str(patch).ok()?;
                merge(
                    &mut patch,
                    &json!({ "metadata": { "resourceVersion": self.version().to_string() } }),
                );
                merge(self.connector.borrow_mut().as_mut()?, &patch);
                reply(0, "")
            }
            _ => return None,
        })
    }

    fn put_secret(&self, verb: &str, input: &str) -> Option<CommandResult> {
        let manifest: Value = serde_json::from_str(input).ok()?;
        let mut metadata = manifest.get("metadata")?.clone();
        let name = metadata.get("name")?.as_str()?.to_owned();
        let mut secrets = self.secrets.borrow_mut();
        let uid = match (verb, secrets.get(&name)) {
            ("create", None) => format!("uid-{}", self.version()),
            ("replace", Some(current))
                if metadata.get("uid")? == &json!(current.uid)
                    && metadata.get("resourceVersion")? == &json!(current.version.to_string()) =>
            {
                current.uid.clone()
            }
            _ => return Some(reply(1, "")),
        };
        let version = self.version();
        let object = metadata.as_object_mut()?;
        object.insert("uid".to_owned(), json!(uid));
        object.insert("resourceVersion".to_owned(), json!(version.to_string()));
        let token = manifest.pointer("/data/token")?.as_str()?.to_owned();
        secrets.insert(
            name,
            Secret {
                uid,
                version,
                metadata,
                token,
            },
        );
        Some(reply(0, ""))
    }

    /// Give the named Secret a new identity, as another writer would.
    pub(crate) fn replace_secret(&self, name: &str) {
        let uid = format!("uid-{}", self.version());
        if let Some(secret) = self.secrets.borrow_mut().get_mut(name) {
            if let Some(slot) = secret.metadata.get_mut("uid") {
                *slot = json!(uid);
            }
            secret.uid = uid;
        }
    }

    fn delete_secret(&self, path: &str, input: &str) -> Option<CommandResult> {
        let name = path.strip_prefix("/api/v1/namespaces/platform/secrets/")?;
        if self.replace_secret_on_delete.get() {
            self.replace_secret(name);
        }
        let options: Value = serde_json::from_str(input).ok()?;
        let mut secrets = self.secrets.borrow_mut();
        let current = secrets.get(name)?;
        let matches = options.pointer("/preconditions/uid")? == &json!(current.uid)
            && options.pointer("/preconditions/resourceVersion")?
                == &json!(current.version.to_string());
        if matches {
            secrets.remove(name);
        }
        Some(reply(i32::from(!matches), ""))
    }
}

/// Restrict or restore write access to a directory.
pub(crate) fn seal(directory: &Path, sealed: bool) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if sealed { 0o500 } else { 0o700 };
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()));
}

/// The connector Deployment that the compatible chart renders.
pub(crate) fn connector_deployment(values: Option<&Value>) -> Value {
    let value = |pointer: &str| {
        values
            .and_then(|values| values.pointer(pointer))
            .cloned()
            .unwrap_or_default()
    };
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {
            "name": "cloudflared", "namespace": "platform", "generation": 1,
            "resourceVersion": "1",
        },
        "spec": {
            "replicas": 1,
            "template": {
                "metadata": {},
                "spec": {"containers": [{"name": "cloudflared", "env": [{
                    "name": "TUNNEL_TOKEN",
                    "valueFrom": {"secretKeyRef": {
                        "name": value("/tunnelTokenSecret/name"),
                        "key": value("/tunnelTokenSecret/key"),
                    }},
                }]}]},
            },
        },
    })
}

impl Executor for Fixture {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        let mut args: Vec<String> = request
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if self.connector_helm.is_some() {
            for arg in &args {
                helm::reject_fixture_credential(arg, "provider arguments")?;
            }
        }
        if let Some(at) = args
            .iter()
            .position(|arg| arg == "--context" || arg == "--kube-context")
        {
            let bound: Vec<_> = args.drain(at..=at + 1).collect();
            assert_eq!(bound.last(), Some(&self.context_name()));
        }
        let values = args
            .iter()
            .position(|arg| arg == "--values")
            .and_then(|at| args.get(at + 1))
            .map(|path| {
                let text = std::fs::read_to_string(path).map_err(|_| {
                    Error::new(ErrorCode::Provider, "Cannot read the Helm values file.")
                })?;
                if self.connector_helm.is_some() {
                    helm::reject_fixture_credential(&text, "the Helm values file")?;
                }
                serde_json::from_str(&text)
                    .map_err(|_| Error::new(ErrorCode::Provider, "Helm values must be valid JSON."))
            })
            .transpose()?;
        let input = String::from_utf8_lossy(request.input).into_owned();
        self.calls.borrow_mut().push(Call {
            program: request.program,
            args: args.clone(),
            input: input.clone(),
            values: values.clone(),
        });
        let parts: Vec<_> = args.iter().map(String::as_str).collect();
        if request.program == Program::Helm
            && matches!(parts.first(), Some(&("list" | "get" | "history")))
            && let Some(fault) = self.read_faults.borrow().get("helm")
        {
            return Ok(match fault {
                ReadFault::Denied => reply(1, ""),
                ReadFault::Malformed => reply(0, "[{\"name\": 1}]"),
            });
        }
        if request.program == Program::Helm
            && parts.starts_with(&["get", "values"])
            && let Some(fault) = self.read_faults.borrow().get("values")
        {
            return Ok(match fault {
                ReadFault::Denied => reply(1, ""),
                ReadFault::Malformed => reply(0, "{\"broken\":"),
            });
        }
        let result = match request.program {
            Program::Docker => self.docker(&parts),
            Program::Kind => self.kind(&parts),
            Program::Helm => self.helm(&parts, values.as_ref())?,
            Program::Kubectl => self.kubectl(&parts, &input),
            Program::Make | Program::Browser => None,
        };
        Ok(result.unwrap_or_else(|| panic!("unexpected provider call: {}", args.join(" "))))
    }

    fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, Error> {
        Ok(ApiConnection::Connected)
    }

    fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, Error> {
        Ok(ApiReadiness::Ready)
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        if self.interrupted.get() {
            Err(Error::new(ErrorCode::Interrupted, "Interrupted."))
        } else {
            Ok(())
        }
    }

    fn now(&self) -> Instant {
        self.started + self.paused.get()
    }

    fn pause(&self, duration: Duration) {
        self.paused.set(self.paused.get() + duration);
    }
}

/// Consumer exclusion that the fixture provider offers for credential cleanup.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Fence {
    #[default]
    Enforced,
    Unsupported,
}

/// Admissions of a compatible provider with an adjustable routing profile.
pub(crate) struct Profile {
    pub(crate) connector: RefCell<Result<ConnectorChart, ix_tunnel::Error>>,
    /// Hosts that the connector forwards.
    pub(crate) hosts: RefCell<Vec<Hostname>>,
    /// Umbrella entry by release name. Other releases are single services.
    pub(crate) entries: RefCell<BTreeMap<String, String>>,
    /// Admitted host suffixes, or `None` when the profile is unavailable.
    pub(crate) suffixes: RefCell<Option<Vec<String>>>,
    pub(crate) revision: Cell<u64>,
    /// Advance the revision after each answer.
    pub(crate) revising: Cell<bool>,
    pub(crate) fence: Cell<Fence>,
    pub(crate) routes: RefCell<Vec<Route>>,
    /// Number of registry downloads.
    pub(crate) fetched: Cell<usize>,
    chart: PathBuf,
}

impl Profile {
    pub(crate) fn new(chart: &Path, suffixes: &[&str]) -> Self {
        Self {
            connector: RefCell::new(Ok(ConnectorChart {
                chart: CONNECTOR_CHART.to_owned(),
                origin: ChartOrigin::Local(chart.to_owned()),
                secret_name_value: "tunnelTokenSecret.name".to_owned(),
                secret_key_value: "tunnelTokenSecret.key".to_owned(),
                hosts_value: "routing.hosts".to_owned(),
            })),
            hosts: RefCell::new(hosts(&["docs.example.dev"])),
            entries: RefCell::default(),
            suffixes: RefCell::new(Some(
                suffixes.iter().map(|&suffix| suffix.to_owned()).collect(),
            )),
            revision: Cell::new(1),
            revising: Cell::new(false),
            fence: Cell::default(),
            routes: RefCell::default(),
            fetched: Cell::new(0),
            chart: chart.to_owned(),
        }
    }

    pub(crate) fn admit_only(&self, suffixes: &[&str]) {
        *self.suffixes.borrow_mut() =
            Some(suffixes.iter().map(|&suffix| suffix.to_owned()).collect());
    }
}

pub(crate) fn hosts(names: &[&str]) -> Vec<Hostname> {
    names
        .iter()
        .map(|name| Hostname::try_new(name).unwrap_or_else(|error| panic!("{error}")))
        .collect()
}

fn denied(message: &'static str) -> ix_tunnel::Error {
    ix_tunnel::Error::new(ix_tunnel::ErrorCode::Unadmitted, message)
}

impl Authority for Profile {
    fn connector_chart(&self) -> Result<ConnectorChart, ix_tunnel::Error> {
        self.connector.borrow().clone()
    }

    fn connector_hosts(
        &self,
        _cluster: &ClusterIdentity,
    ) -> Result<Vec<Hostname>, ix_tunnel::Error> {
        Ok(self.hosts.borrow().clone())
    }

    fn fetch_connector_chart(
        &self,
        _chart: &ConnectorChart,
        registry: &SecretValue,
    ) -> Result<PathBuf, ix_tunnel::Error> {
        assert_eq!(registry.expose_secret(), REGISTRY_SENTINEL);
        self.fetched.set(self.fetched.get() + 1);
        Ok(self.chart.clone())
    }

    fn installed_chart(
        &self,
        release: &InstalledRelease,
    ) -> Result<AdmittedChart, ix_tunnel::Error> {
        Ok(AdmittedChart {
            path: self.chart.clone(),
            chart: release.chart.clone(),
            entry: self.entries.borrow().get(release.name.as_str()).cloned(),
        })
    }

    fn admit_route(&self, route: &Route) -> Result<RoutingAdmission, ix_tunnel::Error> {
        self.routes.borrow_mut().push(route.clone());
        let suffixes = self.suffixes.borrow();
        let suffixes = suffixes
            .as_ref()
            .ok_or_else(|| denied("The routing profile is unavailable."))?;
        if !suffixes
            .iter()
            .any(|suffix| route.host.as_str().ends_with(suffix.as_str()))
        {
            return Err(denied("The routing profile does not admit this host."));
        }
        let revision = self.revision.get();
        if self.revising.get() {
            self.revision.set(revision + 1);
        }
        Ok(RoutingAdmission {
            profile_revision: revision.to_string(),
            route: route.clone(),
        })
    }

    fn exclude_consumers(
        &self,
        _secret: &SecretIdentity,
        work: &mut dyn FnMut() -> Result<(), ix_tunnel::Error>,
    ) -> Result<(), ix_tunnel::Error> {
        match self.fence.get() {
            Fence::Enforced => work(),
            Fence::Unsupported => Err(denied("No consumer exclusion.")),
        }
    }
}
