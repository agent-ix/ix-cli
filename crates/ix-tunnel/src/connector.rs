// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The `platform/cloudflared` installation and its credential Secret (FR-122 through FR-124).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_cluster::Executor;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use crate::controller::Tunnel;
use crate::provider::{Provider, args, decode, malformed, values_file};
use crate::state::SecretIdentity;
use crate::{Authority, Error, ErrorCode, Hostname, InstalledRelease};

pub(crate) const NAMESPACE: &str = "platform";
pub(crate) const RELEASE: &str = "cloudflared";
const SECRET: &str = "ix-cloudflared-token";
const SECRET_KEY: &str = "token";
const TOKEN_VARIABLE: &str = "TUNNEL_TOKEN";
const MANAGER_LABEL: &str = "app.kubernetes.io/managed-by";
const MANAGER: &str = "ix";
const OWNER_ANNOTATION: &str = "org.agent-ix.tunnel.release";
const OWNER: &str = "platform/cloudflared";
/// Identifies one publication of the Secret that running pods do not have yet. It holds the
/// superseded Secret version, or the Deployment version when the Secret was missing. The connector
/// carries the same value on its pod template once it was restarted for that publication.
const ROTATION_ANNOTATION: &str = "org.agent-ix.tunnel.rotation";
const CONFIG_FILE: &str = "/data/config.yaml";
const NOT_FOUND: &str = "http_status:404";
const ROLLOUT_LIMIT: Duration = Duration::from_mins(10);
const ROLLOUT_INTERVAL: Duration = Duration::from_secs(2);

/// Where the admitted connector chart comes from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChartOrigin {
    /// A verified local chart, which needs no registry access.
    Local(PathBuf),
    /// The chart is fetched by its verified digest with the registry credential.
    Registry,
}

/// A connector chart with verified support for a credential Secret reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectorChart {
    /// Chart in Helm's `<name>-<version>` form.
    pub chart: String,
    /// Source of the chart files.
    pub origin: ChartOrigin,
    /// Dotted Helm value path that takes the Secret name.
    pub secret_name_value: String,
    /// Dotted Helm value path that takes the key inside the Secret.
    pub secret_key_value: String,
    /// Dotted Helm value path that takes the list of forwarded hosts.
    pub hosts_value: String,
}

/// Credentials resolved for one start.
pub struct Credentials {
    /// Cloudflare tunnel token.
    pub token: SecretValue,
    /// Registry credential, needed only for a chart from the registry.
    pub registry: Option<SecretValue>,
}

/// Confirmed result of a connector start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectorOutcome {
    /// The matching installation was already ready and stays as it is.
    Retained,
    /// Missing or changed parts were applied and the workload is ready.
    Reconciled,
}

/// Why a credential stays in the cluster after its connector was removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeferredCleanup {
    /// The provider cannot keep new consumers from referencing the Secret.
    Unfenced,
    /// A workload still references the Secret.
    InUse,
    /// The Secret was replaced, changed or taken over since it was recorded.
    Changed,
}

/// Confirmed result of a connector removal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConnectorRemoval {
    /// Whether this run removed the release. `false` means that it was already absent.
    pub removed: bool,
    /// Set when the recorded credential Secret remains in the cluster.
    pub deferred: Option<DeferredCleanup>,
}

#[derive(Clone, Copy)]
enum Stage {
    Admitted,
    Secret,
    Release,
}

impl Stage {
    /// Keep the failure class and name the last step that the cluster confirmed.
    #[implements("FR-123-AC-3")]
    fn wrap(self, error: &Error) -> Error {
        let stage = match self {
            Self::Admitted => "the chart is verified and no connector change is confirmed",
            Self::Secret => "the credential Secret is published",
            Self::Release => "the Helm release is applied",
        };
        Error::new(
            error.code(),
            format!("{error} Last confirmed stage: {stage}."),
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretMetadata {
    uid: String,
    resource_version: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

pub(crate) struct ObservedSecret {
    pub(crate) identity: SecretIdentity,
    native: bool,
    rotation: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Deployment {
    metadata: DeploymentMetadata,
    spec: DeploymentSpec,
    #[serde(default)]
    status: DeploymentStatus,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeploymentMetadata {
    #[serde(default)]
    resource_version: String,
    #[serde(default)]
    generation: u64,
}

#[derive(Deserialize)]
struct DeploymentSpec {
    #[serde(default = "one")]
    replicas: u64,
    template: PodTemplate,
}

const fn one() -> u64 {
    1
}

#[derive(Deserialize)]
struct PodTemplate {
    #[serde(default)]
    metadata: Option<crate::provider::Metadata>,
    spec: PodSpec,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodSpec {
    containers: Vec<Container>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Container {
    #[serde(default)]
    env: Vec<Variable>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Variable {
    name: String,
    #[serde(default)]
    value_from: Option<VariableSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VariableSource {
    #[serde(default)]
    secret_key_ref: Option<SecretKeyRef>,
}

#[derive(Deserialize)]
struct SecretKeyRef {
    name: String,
    key: String,
}

/// The cloudflared configuration that a chart renders.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectorConfig {
    ingress: Vec<IngressRule>,
    #[serde(default)]
    origin_request: OriginRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IngressRule {
    hostname: Option<String>,
    path: Option<String>,
    service: String,
    #[serde(default)]
    origin_request: OriginRequest,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginRequest {
    http_host_header: Option<String>,
}

impl OriginRequest {
    fn keeps_host(&self) -> bool {
        self.http_host_header.as_deref().is_none_or(str::is_empty)
    }
}

impl ConnectorConfig {
    /// Whether exactly the given hosts are forwarded and every other request gets status 404.
    fn forwards_only(&self, hosts: &[Hostname]) -> bool {
        let Some((last, rules)) = self.ingress.split_last() else {
            return false;
        };
        last.hostname.is_none()
            && last.path.is_none()
            && last.service == NOT_FOUND
            && self.origin_request.keeps_host()
            && rules.len() == hosts.len()
            && rules.iter().zip(hosts).all(|(rule, host)| {
                rule.hostname.as_deref() == Some(host.as_str())
                    && rule.path.is_none()
                    && rule.origin_request.keeps_host()
            })
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct DeploymentStatus {
    observed_generation: u64,
    replicas: u64,
    updated_replicas: u64,
    available_replicas: u64,
    conditions: Vec<Condition>,
}

#[derive(Deserialize)]
struct Condition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
    #[serde(default)]
    reason: String,
}

/// Observed readiness of the selected Deployment generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Rollout {
    Absent,
    Progressing,
    Ready,
    Failed,
}

impl Deployment {
    /// Whether every token variable reads the native Secret, and at least one does.
    fn reads_native_secret(&self) -> bool {
        let mut variables = self
            .spec
            .template
            .spec
            .containers
            .iter()
            .flat_map(|container| &container.env)
            .filter(|variable| variable.name == TOKEN_VARIABLE)
            .peekable();
        variables.peek().is_some()
            && variables.all(|variable| {
                variable
                    .value_from
                    .as_ref()
                    .and_then(|source| source.secret_key_ref.as_ref())
                    .is_some_and(|secret| secret.name == SECRET && secret.key == SECRET_KEY)
            })
    }

    fn rotation(&self) -> Option<&str> {
        self.spec
            .template
            .metadata
            .as_ref()?
            .annotations
            .get(ROTATION_ANNOTATION)
            .map(String::as_str)
    }

    #[implements("FR-125-AC-1")]
    fn rollout(&self) -> Rollout {
        let status = &self.status;
        let wanted = self.spec.replicas;
        let current = status.observed_generation >= self.metadata.generation;
        let stalled = status.conditions.iter().any(|condition| {
            condition.kind == "Progressing"
                && condition.status == "False"
                && condition.reason == "ProgressDeadlineExceeded"
        });
        if current && stalled {
            Rollout::Failed
        } else if current
            && wanted > 0
            && status.replicas == wanted
            && status.updated_replicas == wanted
            && status.available_replicas == wanted
        {
            Rollout::Ready
        } else {
            Rollout::Progressing
        }
    }
}

impl<E: Executor> Provider<'_, E> {
    fn object(&self, kind: &str, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        let output = self.read(args([
            "get",
            kind,
            name,
            "--namespace",
            NAMESPACE,
            "--ignore-not-found",
            "--output",
            "json",
        ]))?;
        Ok((!output.iter().all(u8::is_ascii_whitespace)).then_some(output))
    }

    fn deployment(&self) -> Result<Option<Deployment>, Error> {
        self.object("deployments.apps", RELEASE)?
            .map(|output| decode(&output))
            .transpose()
    }

    pub(crate) fn rollout(&self) -> Result<Rollout, Error> {
        Ok(self
            .deployment()?
            .map_or(Rollout::Absent, |deployment| deployment.rollout()))
    }

    /// Observe the credential Secret without requesting its data.
    fn secret(&self) -> Result<Option<ObservedSecret>, Error> {
        let output = self.read(args([
            "get",
            "secret",
            SECRET,
            "--namespace",
            NAMESPACE,
            "--ignore-not-found",
            "--output",
            "jsonpath={.metadata}",
        ]))?;
        if output.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        let metadata: SecretMetadata = decode(&output)?;
        let marked = |map: &BTreeMap<String, String>, key: &str, value: &str| {
            map.get(key).is_some_and(|found| found == value)
        };
        Ok(Some(ObservedSecret {
            native: marked(&metadata.labels, MANAGER_LABEL, MANAGER)
                && marked(&metadata.annotations, OWNER_ANNOTATION, OWNER),
            rotation: metadata.annotations.get(ROTATION_ANNOTATION).cloned(),
            identity: SecretIdentity {
                name: SECRET.to_owned(),
                uid: metadata.uid,
                resource_version: metadata.resource_version,
            },
        }))
    }

    fn holds_token(&self, encoded: &str) -> Result<bool, Error> {
        let path = format!("jsonpath={{.data.{SECRET_KEY}}}");
        let output = self.read(args([
            "get",
            "secret",
            SECRET,
            "--namespace",
            NAMESPACE,
            "--output",
            &path,
        ]))?;
        Ok(output.trim_ascii() == encoded.as_bytes())
    }

    /// Create the Secret, or replace exactly the observed version. The token travels on stdin.
    #[implements("FR-123-AC-6")]
    fn publish_secret(
        &self,
        encoded: &str,
        current: Option<&SecretIdentity>,
        rotation: Option<&str>,
    ) -> Result<(), Error> {
        let mut annotations = Map::new();
        annotations.insert(OWNER_ANNOTATION.to_owned(), OWNER.into());
        annotations.extend(rotation.map(|value| (ROTATION_ANNOTATION.to_owned(), value.into())));
        let mut metadata = json!({
            "name": SECRET,
            "namespace": NAMESPACE,
            "labels": { MANAGER_LABEL: MANAGER },
        });
        if let (Some(current), Some(metadata)) = (current, metadata.as_object_mut()) {
            metadata.insert("uid".to_owned(), current.uid.clone().into());
            metadata.insert(
                "resourceVersion".to_owned(),
                current.resource_version.clone().into(),
            );
        }
        if let Some(metadata) = metadata.as_object_mut() {
            metadata.insert("annotations".to_owned(), annotations.into());
        }
        // The manifest is assembled as text so that the token never enters an uncleared value.
        let manifest = Zeroizing::new(format!(
            r#"{{"apiVersion":"v1","kind":"Secret","type":"Opaque","metadata":{metadata},"data":{{"{SECRET_KEY}":"{encoded}"}}}}"#
        ));
        let verb = if current.is_some() {
            "replace"
        } else {
            "create"
        };
        self.write(args([verb, "--filename", "-"]), manifest.as_bytes())
    }

    fn ensure_namespace(&self) -> Result<(), Error> {
        let found = self.read(args([
            "get",
            "namespace",
            NAMESPACE,
            "--ignore-not-found",
            "--output",
            "name",
        ]))?;
        if found.iter().all(u8::is_ascii_whitespace) {
            self.write(args(["create", "namespace", NAMESPACE]), &[])?;
        }
        Ok(())
    }

    /// Render the chart with the Secret reference and the hosts, and check what it would create.
    #[implements("FR-123-AC-1", "FR-123-AC-5", "FR-123-AC-7")]
    fn verify_chart(&self, path: &Path, values: &Path, hosts: &[Hostname]) -> Result<(), Error> {
        let mut command = args(["template", RELEASE]);
        command.push(path.into());
        command.extend(args(["--namespace", NAMESPACE, "--values"]));
        command.push(values.into());
        let output = self.read_helm(command).map_err(|error| {
            // A chart that insists on a literal token fails to render without one.
            if error.code() == ErrorCode::Provider {
                unsupported_chart()
            } else {
                error
            }
        })?;
        let text = std::str::from_utf8(&output).map_err(|_| malformed())?;
        let (mut connectors, mut configurations) = (0_usize, 0_usize);
        for document in yaml_serde::Deserializer::from_str(text) {
            let object = Value::deserialize(document).map_err(|_| malformed())?;
            match object.get("kind").and_then(Value::as_str) {
                Some("Secret") => return Err(unsupported_chart()),
                Some("Deployment") => {
                    let name = object.pointer("/metadata/name").and_then(Value::as_str);
                    let deployment: Deployment =
                        serde_json::from_value(object.clone()).map_err(|_| malformed())?;
                    if name != Some(RELEASE) || !deployment.reads_native_secret() {
                        return Err(unsupported_chart());
                    }
                    connectors += 1;
                }
                Some("ConfigMap") => {
                    let Some(config) = object.pointer(CONFIG_FILE).and_then(Value::as_str) else {
                        continue;
                    };
                    if !yaml_serde::from_str::<ConnectorConfig>(config)
                        .is_ok_and(|config| config.forwards_only(hosts))
                    {
                        return Err(unrouted_chart());
                    }
                    configurations += 1;
                }
                _ => {}
            }
        }
        match (connectors, configurations) {
            (1, 1) => Ok(()),
            (1, _) => Err(unrouted_chart()),
            _ => Err(unsupported_chart()),
        }
    }

    /// Whether the installed connector was released with exactly these hosts.
    #[implements("FR-123-AC-7")]
    fn has_hosts(
        &self,
        release: &InstalledRelease,
        path: &str,
        hosts: &[Hostname],
    ) -> Result<bool, Error> {
        let installed: Option<Vec<String>> = self.value(release, path)?;
        Ok(installed.is_some_and(|installed| {
            installed
                .iter()
                .map(String::as_str)
                .eq(hosts.iter().map(Hostname::as_str))
        }))
    }

    #[implements("FR-123-AC-3")]
    fn await_rollout(&self) -> Result<(), Error> {
        let unresolved = || {
            Error::new(
                ErrorCode::Unresolved,
                "The connector did not become ready within ten minutes, and its outcome is unknown.",
            )
        };
        let deadline = self
            .executor
            .now()
            .checked_add(ROLLOUT_LIMIT)
            .ok_or_else(unresolved)?;
        loop {
            match self.rollout()? {
                Rollout::Ready => return Ok(()),
                Rollout::Failed => {
                    return Err(Error::new(
                        ErrorCode::Failed,
                        "The connector rollout failed.",
                    ));
                }
                Rollout::Absent | Rollout::Progressing => {}
            }
            if self.executor.now() >= deadline {
                return Err(unresolved());
            }
            self.executor.check_cancelled()?;
            self.executor.pause(ROLLOUT_INTERVAL);
        }
    }

    /// Whether any workload or service account in the namespace still names the Secret.
    fn secret_in_use(&self) -> Result<bool, Error> {
        let output = self.read(args([
            "get",
            "pods,deployments.apps,replicasets.apps,statefulsets.apps,daemonsets.apps,jobs.batch,\
             cronjobs.batch,serviceaccounts,ingresses.networking.k8s.io",
            "--namespace",
            NAMESPACE,
            "--output",
            "json",
        ]))?;
        let list: Value = decode(&output)?;
        let items = list
            .get("items")
            .and_then(Value::as_array)
            .ok_or_else(malformed)?;
        Ok(items.iter().any(|item| {
            item.as_object().is_some_and(|object| {
                object
                    .iter()
                    .any(|(key, value)| key != "metadata" && names_secret(value))
            })
        }))
    }

    /// Delete exactly the recorded Secret version.
    #[implements("FR-124-AC-2", "FR-124-AC-4")]
    fn delete_secret(&self, secret: &SecretIdentity) -> Result<(), Error> {
        let path = format!("/api/v1/namespaces/{NAMESPACE}/secrets/{}", secret.name);
        let options = json!({
            "apiVersion": "v1",
            "kind": "DeleteOptions",
            "preconditions": {
                "uid": secret.uid,
                "resourceVersion": secret.resource_version,
            },
        });
        self.write(
            args(["delete", "--raw", &path, "--filename", "-"]),
            options.to_string().as_bytes(),
        )
    }
}

fn names_secret(value: &Value) -> bool {
    match value {
        Value::String(text) => text == SECRET,
        Value::Array(items) => items.iter().any(names_secret),
        Value::Object(fields) => fields.values().any(names_secret),
        _ => false,
    }
}

fn unsupported_chart() -> Error {
    Error::new(
        ErrorCode::Unadmitted,
        "The connector chart does not read its token from the credential Secret reference alone.",
    )
}

fn unrouted_chart() -> Error {
    Error::new(
        ErrorCode::Unadmitted,
        "The connector chart does not limit its forwarding to the approved public hosts.",
    )
}

fn insert_path(
    values: &mut Map<String, Value>,
    path: &str,
    value: impl Into<Value>,
) -> Result<(), Error> {
    let conflict = || Error::invalid("The connector chart declares unusable value paths.");
    let (parents, leaf) = match path.rsplit_once('.') {
        Some((parents, leaf)) => (parents, leaf),
        None => ("", path),
    };
    let mut current = values;
    for part in parents.split('.').filter(|part| !part.is_empty()) {
        current = current
            .entry(part)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(conflict)?;
    }
    if leaf.is_empty() || current.insert(leaf.to_owned(), value.into()).is_some() {
        return Err(conflict());
    }
    Ok(())
}

fn is_connector(release: &InstalledRelease) -> bool {
    release.name.as_str() == RELEASE && release.namespace.as_str() == NAMESPACE
}

/// The chart name without its version, in Helm's `<name>-<version>` form.
fn has_connector_chart(release: &InstalledRelease) -> bool {
    release
        .chart
        .strip_prefix(RELEASE)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|version| version.starts_with(|first: char| first.is_ascii_digit()))
}

impl<E: Executor, A: Authority> Tunnel<'_, E, A> {
    /// The local package of the admitted chart, fetched when the store does not hold it.
    fn connector_package(
        &self,
        chart: &ConnectorChart,
        credentials: &Credentials,
    ) -> Result<PathBuf, Error> {
        match &chart.origin {
            ChartOrigin::Local(path) => Ok(path.clone()),
            ChartOrigin::Registry => {
                let registry = credentials.registry.as_ref().ok_or_else(|| {
                    Error::new(
                        ErrorCode::Credential,
                        "The connector chart needs a registry credential.",
                    )
                })?;
                self.authority.fetch_connector_chart(chart, registry)
            }
        }
    }

    /// Converge the connector to the admitted chart and the given credentials.
    #[implements(
        "FR-123-AC-1",
        "FR-123-AC-2",
        "FR-123-AC-3",
        "FR-123-AC-6",
        "FR-123-AC-7"
    )]
    pub(crate) fn start_connector(
        &self,
        chart: &ConnectorChart,
        hosts: &[Hostname],
        credentials: &Credentials,
    ) -> Result<ConnectorOutcome, Error> {
        let provider = &self.provider;
        let path = self.connector_package(chart, credentials)?;
        let mut values = Map::new();
        insert_path(&mut values, &chart.secret_name_value, SECRET)?;
        insert_path(&mut values, &chart.secret_key_value, SECRET_KEY)?;
        let names: Vec<_> = hosts.iter().map(Hostname::as_str).collect();
        insert_path(&mut values, &chart.hosts_value, names)?;
        let values = values_file(&Value::Object(values))?;
        provider.verify_chart(&path, values.path(), hosts)?;

        let releases = provider.releases()?;
        let release = releases.iter().find(|release| is_connector(release));
        let deployment = provider.deployment()?;
        if let Some(release) = release {
            if !has_connector_chart(release)
                || deployment
                    .as_ref()
                    .is_some_and(|deployment| !deployment.reads_native_secret())
            {
                return Err(Error::conflict(
                    "The installed platform/cloudflared release does not use the IX credential \
                     Secret. Remove it with `ix tunnel down` first.",
                ));
            }
            if !matches!(release.status.as_str(), "deployed" | "failed") {
                return Err(Error::new(
                    ErrorCode::Unresolved,
                    "Another Helm operation on platform/cloudflared has not finished.",
                ));
            }
        } else if deployment.is_some() {
            return Err(Error::conflict(
                "A platform/cloudflared workload exists that Helm does not manage.",
            ));
        }
        let secret = provider.secret()?;
        if secret.as_ref().is_some_and(|secret| !secret.native) {
            return Err(Error::conflict(
                "The connector credential Secret exists and IX does not own it.",
            ));
        }

        let encoded = Zeroizing::new(STANDARD.encode(credentials.token.expose_secret()));
        let current = match &secret {
            Some(_) => provider.holds_token(&encoded)?,
            None => false,
        };
        let rotation = match (&secret, &deployment) {
            (Some(secret), _) if current => secret.rotation.clone(),
            (Some(secret), _) => Some(secret.identity.resource_version.clone()),
            (None, Some(deployment)) => Some(deployment.metadata.resource_version.clone()),
            (None, None) => None,
        };
        let mut changed = false;
        if !current {
            let identity = secret.as_ref().map(|secret| &secret.identity);
            provider
                .ensure_namespace()
                .and_then(|()| provider.publish_secret(&encoded, identity, rotation.as_deref()))
                .map_err(|error| Stage::Admitted.wrap(&error))?;
            changed = true;
        }
        // The credential is in use again, so an earlier deferred cleanup no longer applies.
        self.withdraw_cleanup()
            .map_err(|error| Stage::Secret.wrap(&error))?;

        let matching = match release {
            Some(release)
                if release.is_deployed()
                    && release.chart == chart.chart
                    && deployment.is_some() =>
            {
                provider
                    .has_hosts(release, &chart.hosts_value, hosts)
                    .map_err(|error| Stage::Secret.wrap(&error))?
            }
            _ => false,
        };
        if !matching {
            let mut command = args(["upgrade", "--install", RELEASE]);
            command.push(path.into());
            command.extend(args([
                "--namespace",
                NAMESPACE,
                "--reset-values",
                "--values",
            ]));
            command.push(values.path().into());
            provider
                .write_helm(command)
                .map_err(|error| Stage::Secret.wrap(&error))?;
            changed = true;
        }
        self.converge_rotation(rotation.as_deref(), &mut changed)
            .and_then(|()| provider.await_rollout())
            .map_err(|error| Stage::Release.wrap(&error))?;
        Ok(if changed {
            ConnectorOutcome::Reconciled
        } else {
            ConnectorOutcome::Retained
        })
    }

    /// Restart the connector once for each publication that its running pods do not have.
    #[implements("FR-123-AC-6")]
    fn converge_rotation(&self, rotation: Option<&str>, changed: &mut bool) -> Result<(), Error> {
        let Some(rotation) = rotation else {
            return Ok(());
        };
        let deployment = self.provider.deployment()?;
        if deployment.as_ref().and_then(Deployment::rotation) == Some(rotation) {
            return Ok(());
        }
        let patch = json!({
            "spec": { "template": { "metadata": {
                "annotations": { ROTATION_ANNOTATION: rotation },
            } } },
        });
        self.provider.write(
            args([
                "patch",
                "deployments.apps",
                RELEASE,
                "--namespace",
                NAMESPACE,
                "--type",
                "merge",
                "--patch",
                &patch.to_string(),
            ]),
            &[],
        )?;
        *changed = true;
        Ok(())
    }

    fn withdraw_cleanup(&self) -> Result<(), Error> {
        if self.store.load()?.cleanup(self.identity).is_some() {
            self.store.set_cleanup(self.identity, None)?;
        }
        Ok(())
    }

    /// Remove the selected cluster's connector through the caller's guarded, revision-bound path,
    /// then remove its recorded native credential.
    ///
    /// The first callback binds the selected revision to an opaque guarded identity before this
    /// method records credential cleanup. The second callback must consume that same identity to
    /// uninstall the release under the deployment guard. Credential cleanup and the final
    /// absence check remain inside this method after the callback returns.
    ///
    /// # Errors
    /// Fails for an unavailable observation, a foreign release, a failed marker write or an
    /// unconfirmed removal. A credential that has to stay is reported in the result.
    #[implements("FR-124-AC-1", "FR-124-AC-2", "FR-124-AC-3", "FR-160-AC-4")]
    pub fn down_with<R>(
        &self,
        mut observe_release: impl FnMut(&InstalledRelease) -> Result<R, Error>,
        mut remove_release: impl FnMut(&InstalledRelease, R) -> Result<(), Error>,
    ) -> Result<ConnectorRemoval, Error> {
        let provider = &self.provider;
        let present = || -> Result<Option<InstalledRelease>, Error> {
            Ok(provider.releases()?.into_iter().find(is_connector))
        };
        let removed = if let Some(release) = present()? {
            if !has_connector_chart(&release) {
                return Err(Error::conflict(
                    "The platform/cloudflared release was not installed from a cloudflared chart.",
                ));
            }
            // Capture the guarded release identity before recording cleanup intent. The opaque
            // token must be consumed by the same guarded session after the marker is durable.
            let observed = observe_release(&release)?;
            let native = provider.secret()?.filter(|secret| secret.native);
            if let Some(secret) = native {
                self.store
                    .set_cleanup(self.identity, Some(secret.identity))?;
            }
            remove_release(&release, observed)?;
            if present()?.is_some() {
                return Err(Error::new(
                    ErrorCode::Unresolved,
                    "The platform/cloudflared release is still present after the uninstall.",
                ));
            }
            true
        } else {
            false
        };
        let deferred = match self.store.load()?.cleanup(self.identity) {
            Some(secret) => self.remove_credential(secret)?,
            None => None,
        };
        Ok(ConnectorRemoval { removed, deferred })
    }

    #[implements("FR-124-AC-3", "FR-124-AC-4")]
    fn remove_credential(&self, secret: &SecretIdentity) -> Result<Option<DeferredCleanup>, Error> {
        let provider = &self.provider;
        if let Some(observed) = provider.secret()? {
            if !observed.native || observed.identity != *secret {
                return Ok(Some(DeferredCleanup::Changed));
            }
            let mut deferred = None;
            let fenced = self.authority.exclude_consumers(secret, &mut || {
                if provider.secret_in_use()? {
                    deferred = Some(DeferredCleanup::InUse);
                    return Ok(());
                }
                provider.delete_secret(secret)
            });
            match fenced {
                Err(error) if error.code() == ErrorCode::Unadmitted => {
                    return Ok(Some(DeferredCleanup::Unfenced));
                }
                Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
                // A refused precondition and a lost reply look alike, so the readback decides.
                Err(_) | Ok(()) => {}
            }
            if deferred.is_some() {
                return Ok(deferred);
            }
            if provider.secret()?.is_some() {
                return Ok(Some(DeferredCleanup::Changed));
            }
        }
        self.store.set_cleanup(self.identity, None)?;
        Ok(None)
    }
}
