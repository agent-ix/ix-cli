// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Private Helm render comparison and redacted effect scope.

use std::collections::{BTreeMap, BTreeSet};

use aws_lc_rs::digest::{SHA256, digest};
use ix_cluster::HostPorts;
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::Deserialize;

use crate::effects::unclassified;
use crate::error::{conflict, invalid, unavailable};
use crate::grant::Grant;
use crate::kube::fields;
use crate::openshell;
use crate::operator::{self, Membership};
use crate::{DeployError, ObjectKey, ReleaseKey, ReleaseName};

const MAX_RESOURCES: usize = 2048;
/// Name of the registry Secret that IX manages in each image namespace.
const REGISTRY_SECRET: &str = "ghcr-creds";

/// Helm release context for the prospective operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderMode {
    /// Initial install.
    Install,
    /// Upgrade of an existing release.
    Upgrade,
    /// Removal of an existing release.
    Uninstall,
}

/// Declared deletion points for a Helm hook.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum HookDeletion {
    /// Helm may request deletion immediately before creating the hook.
    BeforeCreation,
    /// Helm may request deletion after a successful hook.
    Succeeded,
    /// Helm may request deletion after a failed hook.
    Failed,
}

/// Opaque equality evidence for one rendered object's complete payload.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Content([u8; 32]);

impl Content {
    /// Read a serialized object and bind its payload to `namespace`, unless it has none.
    ///
    /// # Errors
    /// Refuses bytes that do not contain one object with metadata.
    pub fn parse(bytes: &[u8], namespace: Option<&Namespace>) -> Result<Self, DeployError> {
        let body = yaml_serde::from_slice::<yaml_serde::Value>(bytes)
            .ok()
            .and_then(|body| serde_json::to_value(body).ok())
            .ok_or_else(malformed)?;
        Self::bind(body, namespace)
    }

    fn bind(body: serde_json::Value, namespace: Option<&Namespace>) -> Result<Self, DeployError> {
        let mut body = bound(body, namespace)?;
        body.sort_all_objects();
        let bytes = serde_json::to_vec(&body).map_err(|_| malformed())?;
        let mut content = [0; 32];
        content.copy_from_slice(digest(&SHA256, &bytes).as_ref());
        Ok(Self(content))
    }
}

/// Write the effective namespace into an object that may omit it.
fn bound(
    mut body: serde_json::Value,
    namespace: Option<&Namespace>,
) -> Result<serde_json::Value, DeployError> {
    let metadata = body
        .get_mut("metadata")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(malformed)?;
    if let Some(namespace) = namespace {
        metadata.insert("namespace".to_owned(), namespace.as_str().into());
    }
    Ok(body)
}

/// Whether Kubernetes sets the policy `Always` for an image that states none.
///
/// The tag decides, also beside a digest. Only a digest without a tag has a fixed content.
fn pulls_by_default(image: &str) -> bool {
    let name = image.rsplit('/').next().unwrap_or(image);
    let (tagged, digest) = name
        .split_once('@')
        .map_or((name, None), |(tagged, digest)| (tagged, Some(digest)));
    tagged
        .split_once(':')
        .map_or(digest.is_none(), |(_, tag)| tag == "latest")
}

struct Rendered {
    content: Content,
    body: serde_json::Value,
    hook: Option<BTreeSet<HookDeletion>>,
    child: Option<ReleaseName>,
}

/// Release authority under which rendered documents are classified.
#[derive(Clone)]
pub(crate) struct Binding {
    /// Release that renders or recorded the documents.
    pub(crate) release: ReleaseKey,
    /// Only admitted namespace, or any namespace for a recorded release.
    pub(crate) workload: Option<Namespace>,
    /// Whether each document names the bundled child that renders it.
    pub(crate) bundled: bool,
    /// Objects that the release may hold beside its workload namespace.
    pub(crate) grant: Option<Grant>,
}

/// Redacted scope of a rendered chart in a specific Helm operation mode.
pub struct RenderScope {
    binding: Binding,
    mode: RenderMode,
    objects: BTreeMap<ObjectKey, Rendered>,
    registry_pull: bool,
    /// Namespace and name of each Secret that a pod or a service account names.
    secret_references: BTreeSet<(String, String)>,
    /// Service accounts that pods run as, by namespace and name.
    account_references: BTreeSet<(String, String)>,
    registry_named: bool,
}

impl RenderScope {
    pub(crate) const fn new(binding: Binding, mode: RenderMode) -> Self {
        Self {
            binding,
            mode,
            objects: BTreeMap::new(),
            registry_pull: false,
            secret_references: BTreeSet::new(),
            account_references: BTreeSet::new(),
            registry_named: false,
        }
    }

    /// The Helm operation used to calculate this scope.
    #[must_use]
    pub const fn mode(&self) -> RenderMode {
        self.mode
    }

    /// Classified objects the selected Helm operation would write.
    pub fn objects(&self) -> impl Iterator<Item = &ObjectKey> {
        self.objects.keys()
    }

    /// Each namespace that holds an object of this render, once.
    pub(crate) fn namespaces(&self) -> BTreeSet<&Namespace> {
        self.objects
            .keys()
            .filter_map(ObjectKey::namespace)
            .collect()
    }

    /// Refuse a render that holds only a part of its scoped access profile.
    #[implements("FR-215-AC-3", "FR-19491-AC-4")]
    pub(crate) fn require_whole_profile(&self) -> Result<(), DeployError> {
        match self.binding.grant {
            Some(Grant::Operator) if !operator::is_whole(self.objects()) => Err(conflict(
                "The auth chart renders only a part of the scoped operator profile.",
            )),
            Some(Grant::OpenShell) if !openshell::is_whole(self.objects()) => Err(conflict(
                "The OpenShell chart renders only a part of its namespaced access profile.",
            )),
            _ => Ok(()),
        }
    }

    /// Whether the selected operation renders this object.
    #[must_use]
    pub fn contains(&self, key: &ObjectKey) -> bool {
        self.objects.contains_key(key)
    }

    /// Payload evidence for one rendered object.
    #[must_use]
    pub fn content(&self, key: &ObjectKey) -> Option<Content> {
        self.objects.get(key).map(|object| object.content)
    }

    /// Rendered payload, which may contain protected values.
    pub(crate) fn body(&self, key: &ObjectKey) -> Option<&serde_json::Value> {
        self.objects.get(key).map(|object| &object.body)
    }

    /// Deletion points for the applicable hook on this object.
    #[must_use]
    pub fn hook(&self, key: &ObjectKey) -> Option<&BTreeSet<HookDeletion>> {
        self.objects.get(key)?.hook.as_ref()
    }

    /// Restartable workloads with the bundled child that renders each one.
    pub fn workloads(&self) -> impl Iterator<Item = (&ObjectKey, Option<&ReleaseName>)> {
        self.objects
            .iter()
            .filter(|(key, object)| {
                object.hook.is_none()
                    && matches!(key.kind(), "Deployment" | "DaemonSet" | "StatefulSet")
            })
            .map(|(key, object)| (key, object.child.as_ref()))
    }

    /// Images that the rendered pods run, when no pod needs a registry to start.
    ///
    /// # Errors
    /// Refuses a container without an image and one whose pull policy always reads the registry.
    #[implements("FR-066-AC-8")]
    pub fn cached_images(&self) -> Result<BTreeSet<String>, DeployError> {
        let mut images = BTreeSet::new();
        for (key, object) in &self.objects {
            let spec = match key.kind() {
                "Pod" => "/spec",
                "Deployment" | "DaemonSet" | "StatefulSet" | "ReplicaSet" | "Job" => {
                    "/spec/template/spec"
                }
                "CronJob" => "/spec/jobTemplate/spec/template/spec",
                _ => continue,
            };
            let spec = object.body.pointer(spec).ok_or_else(malformed)?;
            for container in fields(spec, "containers").chain(fields(spec, "initContainers")) {
                let image = container
                    .get("image")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(malformed)?;
                let policy = container
                    .get("imagePullPolicy")
                    .and_then(serde_json::Value::as_str);
                if policy.map_or_else(|| pulls_by_default(image), |policy| policy == "Always") {
                    return Err(unavailable(format!(
                        "Image {image} is pulled on every start, so it cannot run offline. \
                         Set imagePullPolicy to IfNotPresent or Never, or use a fixed tag."
                    )));
                }
                images.insert(image.to_owned());
            }
        }
        Ok(images)
    }

    /// Address of each concrete host that a rendered Ingress declares, once.
    /// An address names the host port of its scheme when the cluster publishes another one.
    #[must_use]
    #[implements("FR-162-AC-3", "FR-162-AC-9")]
    pub fn addresses(&self, ports: HostPorts) -> Vec<String> {
        let mut addresses = Vec::new();
        for (key, object) in &self.objects {
            if key.kind() != "Ingress" || object.hook.is_some() {
                continue;
            }
            for host in ingress_hosts(&object.body) {
                let address = if is_encrypted(&object.body, host) {
                    address("https", host, ports.https(), 443)
                } else {
                    address("http", host, ports.http(), 80)
                };
                if !addresses.contains(&address) {
                    addresses.push(address);
                }
            }
        }
        addresses
    }

    /// Value that a rendered `ConfigMap` declares, or `None` when the render has none.
    #[must_use]
    #[implements("FR-096-AC-5")]
    pub fn config_value(&self, name: &str, key: &str) -> Option<&str> {
        self.objects
            .iter()
            .find(|(object, _)| object.kind() == "ConfigMap" && object.name() == name)?
            .1
            .body
            .get("data")?
            .get(key)?
            .as_str()
    }

    pub(crate) fn children(&self) -> BTreeSet<&ReleaseName> {
        self.objects
            .values()
            .filter_map(|object| object.child.as_ref())
            .collect()
    }

    /// Whether a rendered pod pulls with the managed registry Secret, which needs a token.
    #[must_use]
    pub const fn registry_pull(&self) -> bool {
        self.registry_pull
    }

    /// First Secret that a pod can read and that the release does not create.
    #[implements("FR-181-AC-8")]
    pub(crate) fn foreign_secret(&self) -> Option<(&str, &str)> {
        self.not_created("Secret", &self.secret_references)
    }

    /// First service account that a pod runs as and that the release does not create.
    #[implements("FR-181-AC-8")]
    pub(crate) fn foreign_account(&self) -> Option<(&str, &str)> {
        self.not_created("ServiceAccount", &self.account_references)
    }

    fn not_created<'a>(
        &'a self,
        kind: &str,
        references: &'a BTreeSet<(String, String)>,
    ) -> Option<(&'a str, &'a str)> {
        let created = self
            .objects()
            .filter(|key| key.kind() == kind)
            .filter_map(|key| Some((key.namespace()?.as_str(), key.name())))
            .collect::<BTreeSet<_>>();
        references
            .iter()
            .map(|(namespace, name)| (namespace.as_str(), name.as_str()))
            .filter(|(namespace, name)| {
                !(kind == "Secret"
                    && self.binding.grant == Some(Grant::OpenShell)
                    && openshell::prerequisite_secret(namespace, name))
            })
            .find(|reference| !created.contains(reference))
    }

    /// Whether any object, an inactive hook included, names the managed registry Secret.
    pub(crate) const fn registry_named(&self) -> bool {
        self.registry_named
    }

    pub(crate) fn same_effective_content(&self, observed: &Self) -> bool {
        self.mode == observed.mode
            && self.objects.len() == observed.objects.len()
            && self.objects.iter().all(|(key, object)| {
                observed.objects.get(key).is_some_and(|other| {
                    object.content == other.content
                        && object.hook == other.hook
                        && object.child == other.child
                })
            })
    }

    /// Whether documents of the same release and operation have exactly this content.
    pub(crate) fn matches_documents(&self, documents: &str) -> bool {
        let mut other = Self::new(self.binding.clone(), self.mode);
        other.collect(documents.as_bytes()).is_ok() && self.same_effective_content(&other)
    }

    pub(crate) fn collect(&mut self, rendered: &[u8]) -> Result<(), DeployError> {
        let text =
            std::str::from_utf8(rendered).map_err(|_| invalid("Helm rendered invalid UTF-8."))?;
        let mut offset = 0;
        let mut start = 0;
        let mut count = 0;
        for line in text.split_inclusive('\n') {
            if line.trim_end_matches(['\n', '\r', ' ']) == "---" {
                self.collect_document(&text[start..offset], &mut count)?;
                start = offset + line.len();
            }
            offset += line.len();
        }
        self.collect_document(&text[start..], &mut count)
    }

    /// Classify one object that the operation writes and refuse one without authority.
    #[implements("FR-112-AC-1", "FR-215-AC-2", "FR-215-AC-4")]
    fn admitted_key(
        &self,
        object: &ManifestObject,
        body: &serde_json::Value,
    ) -> Result<ObjectKey, DeployError> {
        let (version, kind, name) = (&object.api_version, &object.kind, &object.metadata.name);
        let membership = |key: &ObjectKey| {
            self.binding
                .grant
                .map_or(Membership::Unlisted, |grant| grant.membership(key, body))
        };
        let differs = || self.binding.grant.map_or_else(unclassified, Grant::differs);
        if let Some(key) = ObjectKey::cluster_scoped(version, kind, name) {
            return match membership(&key) {
                Membership::Exact => Ok(key),
                Membership::Differs => Err(differs()),
                Membership::Unlisted => Err(unclassified()),
            };
        }
        let namespace = match &object.metadata.namespace {
            Some(namespace) => Namespace::try_new(namespace)
                .map_err(|_| invalid("Invalid rendered Kubernetes namespace."))?,
            None => self.binding.release.namespace().clone(),
        };
        let foreign = self
            .binding
            .workload
            .as_ref()
            .is_some_and(|admitted| *admitted != namespace);
        let outside = || conflict("A rendered object is outside the admitted workload namespace.");
        let key = ObjectKey::try_new(version, kind, namespace, name)
            .map_err(|error| if foreign { outside() } else { error })?;
        match membership(&key) {
            // A recorded revision is evidence. Its access objects stay exact.
            Membership::Differs if self.binding.workload.is_some() || key.is_access() => {
                Err(differs())
            }
            Membership::Unlisted if foreign => Err(outside()),
            Membership::Unlisted
                if key.is_access() && self.binding.grant == Some(Grant::OpenShell) =>
            {
                Err(invalid(format!(
                    "The OpenShell chart requests an unlisted {} {}.",
                    key.kind(),
                    key.qualified_name()
                )))
            }
            Membership::Unlisted if key.is_access() => Err(unclassified()),
            Membership::Exact | Membership::Unlisted | Membership::Differs => Ok(key),
        }
    }

    fn collect_document(&mut self, document: &str, count: &mut usize) -> Result<(), DeployError> {
        *count += 1;
        if *count > MAX_RESOURCES + 1 {
            return Err(invalid("A Helm chart exceeds the rendered resource limit."));
        }
        if document.trim().is_empty() {
            return Ok(());
        }
        let input = crate::values::decode_for_helm(document.as_bytes()).ok_or_else(malformed)?;
        if input.is_null() {
            return Ok(());
        }
        let body = serde_json::to_value(input).map_err(|_| malformed())?;
        // A later operation can run a hook that is inactive in this mode.
        self.registry_named |= names_registry_secret(&body);
        let object = ManifestObject::deserialize(&body).map_err(|_| malformed())?;
        let mut names = BTreeSet::new();
        secret_names(readers(&body), &mut names);
        let namespace = object
            .metadata
            .namespace
            .as_deref()
            .unwrap_or_else(|| self.binding.release.namespace().as_str());
        self.secret_references
            .extend(names.into_iter().map(|name| (namespace.to_owned(), name)));
        self.account_references
            .extend(service_account(&body).map(|name| (namespace.to_owned(), name.to_owned())));
        let hook = match hook_for(&object.metadata.annotations, self.mode)? {
            Hook::Inactive => return Ok(()),
            Hook::Regular => None,
            Hook::Active(deletion) => Some(deletion),
        };
        let key = self.admitted_key(&object, &body)?;
        let child = if self.binding.bundled {
            bundled_child(&self.binding.release, document)?
        } else {
            None
        };
        self.registry_pull |= references_registry_secret(&body);
        let rendered = Rendered {
            content: Content::bind(body.clone(), key.namespace())?,
            body: bound(body, key.namespace())?,
            hook,
            child,
        };
        if self.objects.insert(key, rendered).is_some() {
            return Err(conflict(
                "A chart renders multiple objects with the same identity.",
            ));
        }
        Ok(())
    }
}

fn malformed() -> DeployError {
    invalid("Helm rendered an invalid Kubernetes object.")
}

/// Read the subchart named by Helm's own source comment.
fn bundled_child(release: &ReleaseKey, document: &str) -> Result<Option<ReleaseName>, DeployError> {
    let origin = document
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(|line| line.strip_prefix("# Source: "))
        .ok_or_else(|| invalid("A rendered object lacks Helm chart provenance."))?;
    let mut segments = origin.split('/');
    if segments.next() != Some(release.name().as_str()) {
        return Err(conflict("A rendered object identifies another chart."));
    }
    if segments.next() != Some("charts") {
        return Ok(None);
    }
    segments
        .next()
        .ok_or_else(|| invalid("Incomplete Helm subchart provenance."))
        .and_then(ReleaseName::try_new)
        .map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestObject {
    api_version: String,
    kind: String,
    metadata: Metadata,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    namespace: Option<String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

enum Hook {
    Regular,
    Inactive,
    Active(BTreeSet<HookDeletion>),
}

#[implements("FR-112-AC-1", "FR-112-AC-3")]
fn hook_for(annotations: &BTreeMap<String, String>, mode: RenderMode) -> Result<Hook, DeployError> {
    let Some(phases) = annotations.get("helm.sh/hook") else {
        return Ok(Hook::Regular);
    };
    let mut applicable = false;
    for phase in phases.split(',').map(str::trim) {
        applicable |= match phase {
            "pre-install" | "post-install" => mode == RenderMode::Install,
            "pre-upgrade" | "post-upgrade" => mode == RenderMode::Upgrade,
            "pre-delete" | "post-delete" => mode == RenderMode::Uninstall,
            "pre-rollback" | "post-rollback" | "test" | "test-success" | "test-failure" => false,
            _ => return Err(invalid("Helm rendered an unclassified hook phase.")),
        };
    }
    if !applicable {
        return Ok(Hook::Inactive);
    }
    let policy = annotations
        .get("helm.sh/hook-delete-policy")
        .map_or("before-hook-creation", String::as_str);
    let deletion = policy
        .split(',')
        .map(str::trim)
        .map(|policy| match policy {
            "before-hook-creation" => Ok(HookDeletion::BeforeCreation),
            "hook-succeeded" => Ok(HookDeletion::Succeeded),
            "hook-failed" => Ok(HookDeletion::Failed),
            _ => Err(invalid(
                "Helm rendered an unclassified hook deletion policy.",
            )),
        })
        .collect::<Result<_, _>>()?;
    Ok(Hook::Active(deletion))
}

fn address(scheme: &str, host: &str, port: u16, usual: u16) -> String {
    if port == usual {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    }
}

fn ingress_hosts(ingress: &serde_json::Value) -> impl Iterator<Item = &str> {
    ingress
        .pointer("/spec/rules")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|rule| rule.get("host")?.as_str())
        .filter(|host| !host.is_empty() && !host.contains('*'))
}

/// Whether a TLS entry of this Ingress covers a host, directly or with a wildcard.
fn is_encrypted(ingress: &serde_json::Value, host: &str) -> bool {
    ingress
        .pointer("/spec/tls")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("hosts")?.as_array())
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .any(|covered| {
            covered == host
                || covered.strip_prefix("*.").is_some_and(|domain| {
                    host.split_once('.')
                        .is_some_and(|(_, parent)| parent == domain)
                })
        })
}

/// Part of an object that gives a pod access to Secrets.
fn readers(body: &serde_json::Value) -> Option<&serde_json::Value> {
    match body.get("kind").and_then(serde_json::Value::as_str) {
        Some("ServiceAccount") => Some(body),
        // Only a hook that the present operation does not run may be a bare pod.
        Some("Pod") => body.get("spec"),
        _ => POD_SPECS.iter().find_map(|pointer| body.pointer(pointer)),
    }
}

/// Service account that a pod of this object runs as, unless it is the namespace default.
fn service_account(body: &serde_json::Value) -> Option<&str> {
    let pod = match body.get("kind").and_then(serde_json::Value::as_str) {
        Some("ServiceAccount") => return None,
        _ => readers(body)?,
    };
    ["serviceAccountName", "serviceAccount"]
        .iter()
        .filter_map(|field| pod.get(field).and_then(serde_json::Value::as_str))
        .find(|name| !matches!(*name, "" | "default"))
}

/// Collect every Secret name below one value. A reference without a name is empty.
fn secret_names(value: Option<&serde_json::Value>, names: &mut BTreeSet<String>) {
    use serde_json::Value;
    let name = |reference: &Value| {
        reference
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    match value {
        Some(Value::Array(entries)) => {
            for entry in entries {
                secret_names(Some(entry), names);
            }
        }
        Some(Value::Object(fields)) => {
            for (field, child) in fields {
                match field.as_str() {
                    "imagePullSecrets" | "secrets" => {
                        names.extend(child.as_array().into_iter().flatten().map(name));
                    }
                    "secretName" => {
                        names.insert(child.as_str().unwrap_or_default().to_owned());
                    }
                    // A volume names its Secret as `secretName`, a projected source as `name`.
                    "secret" if child.get("secretName").is_none() => {
                        names.insert(name(child));
                    }
                    "secretKeyRef" => {
                        names.insert(name(child));
                    }
                    reference if reference.ends_with("ecretRef") => {
                        names.insert(name(child));
                    }
                    _ => {}
                }
                secret_names(Some(child), names);
            }
        }
        _ => {}
    }
}

/// Places of a pod specification in the admitted workload kinds.
const POD_SPECS: [&str; 2] = [
    "/spec/template/spec",
    "/spec/jobTemplate/spec/template/spec",
];

/// Whether any value of an object is the name of the managed registry Secret.
///
/// This matches the name in every field, so it needs no list of the fields that can hold a
/// Secret reference.
#[implements("FR-181-AC-7")]
fn names_registry_secret(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => text == REGISTRY_SECRET,
        serde_json::Value::Array(items) => items.iter().any(names_registry_secret),
        serde_json::Value::Object(fields) => fields.values().any(names_registry_secret),
        _ => false,
    }
}

/// Whether an object pulls GHCR images with, or grants pods, the managed registry Secret.
fn references_registry_secret(body: &serde_json::Value) -> bool {
    let names_secret = |owner: &serde_json::Value| {
        owner
            .get("imagePullSecrets")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|references| {
                references.iter().any(|reference| {
                    reference.get("name").and_then(serde_json::Value::as_str)
                        == Some(REGISTRY_SECRET)
                })
            })
    };
    if body.get("kind").and_then(serde_json::Value::as_str) == Some("ServiceAccount") {
        return names_secret(body);
    }
    POD_SPECS
        .iter()
        .filter_map(|pointer| body.pointer(pointer))
        .any(|pod| {
            names_secret(pod)
                && ["containers", "initContainers"]
                    .iter()
                    .filter_map(|field| pod.get(field).and_then(serde_json::Value::as_array))
                    .flatten()
                    .filter_map(|container| container.get("image"))
                    .filter_map(serde_json::Value::as_str)
                    .any(|image| image.starts_with("ghcr.io/"))
        })
}
