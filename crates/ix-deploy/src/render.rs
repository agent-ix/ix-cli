// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Private Helm render comparison and redacted effect scope.

use std::collections::{BTreeMap, BTreeSet};

use aws_lc_rs::digest::{SHA256, digest};
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::Deserialize;

use crate::error::{conflict, invalid};
use crate::{DeployError, DesiredRelease, ObjectKey, ReleaseName};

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
    /// Read a serialized object and bind its payload to `namespace`.
    ///
    /// # Errors
    /// Refuses bytes that do not contain one object with metadata.
    pub fn parse(bytes: &[u8], namespace: &Namespace) -> Result<Self, DeployError> {
        let body = yaml_serde::from_slice::<yaml_serde::Value>(bytes)
            .ok()
            .and_then(|body| serde_json::to_value(body).ok())
            .ok_or_else(malformed)?;
        Self::bind(body, namespace)
    }

    fn bind(mut body: serde_json::Value, namespace: &Namespace) -> Result<Self, DeployError> {
        body.get_mut("metadata")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(malformed)?
            .insert("namespace".to_owned(), namespace.as_str().into());
        body.sort_all_objects();
        let bytes = serde_json::to_vec(&body).map_err(|_| malformed())?;
        let mut content = [0; 32];
        content.copy_from_slice(digest(&SHA256, &bytes).as_ref());
        Ok(Self(content))
    }
}

#[derive(Eq, PartialEq)]
struct Rendered {
    content: Content,
    hook: Option<BTreeSet<HookDeletion>>,
    child: Option<ReleaseName>,
}

/// Redacted scope of a rendered chart in a specific Helm operation mode.
pub struct RenderScope {
    mode: RenderMode,
    objects: BTreeMap<ObjectKey, Rendered>,
    registry_pull: bool,
    registry_named: bool,
}

impl RenderScope {
    pub(crate) const fn new(mode: RenderMode) -> Self {
        Self {
            mode,
            objects: BTreeMap::new(),
            registry_pull: false,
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

    pub(crate) fn children(&self) -> BTreeSet<&ReleaseName> {
        self.objects
            .values()
            .filter_map(|object| object.child.as_ref())
            .collect()
    }

    pub(crate) const fn registry_pull(&self) -> bool {
        self.registry_pull
    }

    /// Whether any object, an inactive hook included, names the managed registry Secret.
    pub(crate) const fn registry_named(&self) -> bool {
        self.registry_named
    }

    pub(crate) fn same_effective_content(&self, observed: &Self) -> bool {
        self.mode == observed.mode && self.objects == observed.objects
    }

    pub(crate) fn collect(
        &mut self,
        release: &DesiredRelease,
        rendered: &[u8],
    ) -> Result<(), DeployError> {
        let text =
            std::str::from_utf8(rendered).map_err(|_| invalid("Helm rendered invalid UTF-8."))?;
        let mut offset = 0;
        let mut start = 0;
        let mut count = 0;
        for line in text.split_inclusive('\n') {
            if line.trim_end_matches(['\n', '\r', ' ']) == "---" {
                self.collect_document(release, &text[start..offset], &mut count)?;
                start = offset + line.len();
            }
            offset += line.len();
        }
        self.collect_document(release, &text[start..], &mut count)
    }

    fn collect_document(
        &mut self,
        release: &DesiredRelease,
        document: &str,
        count: &mut usize,
    ) -> Result<(), DeployError> {
        *count += 1;
        if *count > MAX_RESOURCES + 1 {
            return Err(invalid("A Helm chart exceeds the rendered resource limit."));
        }
        if document.trim().is_empty() {
            return Ok(());
        }
        let input: yaml_serde::Value =
            crate::values::decode(document.as_bytes()).ok_or_else(malformed)?;
        if input.is_null() {
            return Ok(());
        }
        let body = serde_json::to_value(input).map_err(|_| malformed())?;
        // A later operation can run a hook that is inactive in this mode.
        self.registry_named |= names_registry_secret(&body);
        let object = ManifestObject::deserialize(&body).map_err(|_| malformed())?;
        let hook = match hook_for(&object.metadata.annotations, self.mode)? {
            Hook::Inactive => return Ok(()),
            Hook::Regular => None,
            Hook::Active(deletion) => Some(deletion),
        };
        let namespace = match object.metadata.namespace {
            Some(namespace) => Namespace::try_new(&namespace)
                .map_err(|_| invalid("Invalid rendered Kubernetes namespace."))?,
            None => release.key.namespace().clone(),
        };
        if namespace != release.workload_namespace {
            return Err(conflict(
                "A rendered object is outside the admitted workload namespace.",
            ));
        }
        let key = ObjectKey::try_new(
            &object.api_version,
            &object.kind,
            namespace,
            &object.metadata.name,
        )?;
        let child = if release.source {
            None
        } else {
            bundled_child(release, document)?
        };
        self.registry_pull |= references_registry_secret(&body);
        let rendered = Rendered {
            content: Content::bind(body, key.namespace())?,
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
fn bundled_child(
    release: &DesiredRelease,
    document: &str,
) -> Result<Option<ReleaseName>, DeployError> {
    let origin = document
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(|line| line.strip_prefix("# Source: "))
        .ok_or_else(|| invalid("A rendered object lacks Helm chart provenance."))?;
    let mut segments = origin.split('/');
    if segments.next() != Some(release.key.name().as_str()) {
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
            "pre-delete" | "post-delete" | "pre-rollback" | "post-rollback" | "test"
            | "test-success" | "test-failure" => false,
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
    [
        "/spec/template/spec",
        "/spec/jobTemplate/spec/template/spec",
    ]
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
