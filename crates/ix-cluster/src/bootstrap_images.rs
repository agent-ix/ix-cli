// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Offline image evidence from infrastructure manifests and server dry-runs (FR-066).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::bootstrap_admission::WebhookConfiguration;
use crate::{Error, ErrorCode};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    api_version: String,
    kind: String,
    metadata: Metadata,
    #[serde(default)]
    spec: Value,
    #[serde(flatten)]
    admission: WebhookConfiguration,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    namespace: Option<String>,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct WorkloadId {
    kind: String,
    namespace: String,
    name: String,
}

pub(crate) struct Workloads(BTreeMap<WorkloadId, Value>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Workload {
    containers: Vec<Container>,
    #[serde(default)]
    init_containers: Vec<Container>,
    #[serde(default)]
    ephemeral_containers: Vec<Container>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Container {
    image: String,
    image_pull_policy: Option<String>,
}

impl Workloads {
    pub(crate) fn candidate(bytes: &[u8], namespace: &str) -> Result<Self, Error> {
        let mut workloads = Self(BTreeMap::new());
        for document in yaml_serde::Deserializer::from_slice(bytes) {
            if let Some(resource) =
                Option::<Resource>::deserialize(document).map_err(|_| unverifiable())?
            {
                workloads.add(resource, namespace)?;
            }
        }
        if workloads.0.is_empty() {
            return Err(unverifiable());
        }
        workloads.images()?;
        Ok(workloads)
    }

    pub(crate) fn effective(&self, bytes: &[u8], default_namespace: &str) -> Result<Self, Error> {
        let mut workloads = Self(BTreeMap::new());
        for result in serde_json::Deserializer::from_slice(bytes).into_iter::<Value>() {
            let value = result.map_err(|_| unverifiable())?;
            if value.get("kind").and_then(Value::as_str) == Some("List") {
                let items = value
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or_else(unverifiable)?;
                for item in items {
                    let resource = Resource::deserialize(item).map_err(|_| unverifiable())?;
                    workloads.add(resource, default_namespace)?;
                }
            } else {
                let resource = Resource::deserialize(value).map_err(|_| unverifiable())?;
                workloads.add(resource, default_namespace)?;
            }
        }
        if self.0.keys().ne(workloads.0.keys()) {
            return Err(unverifiable());
        }
        Ok(workloads)
    }

    pub(crate) fn images(&self) -> Result<BTreeSet<String>, Error> {
        let mut images = BTreeSet::new();
        for template in self.0.values() {
            images.extend(container_images(
                template.get("spec").ok_or_else(unverifiable)?,
            )?);
        }
        Ok(images)
    }

    pub(crate) fn pod_probes(&self) -> impl Iterator<Item = Value> + '_ {
        self.0
            .iter()
            .filter(|(id, _)| id.kind != "Pod")
            .map(|(id, template)| {
                json!({
                    "apiVersion": "v1",
                    "kind": "Pod",
                    "metadata": {
                        "generateName": "ix-offline-preflight-",
                        "namespace": id.namespace,
                        "labels": template.pointer("/metadata/labels"),
                        "annotations": template.pointer("/metadata/annotations"),
                    },
                    "spec": template.get("spec"),
                })
            })
    }

    fn add(&mut self, resource: Resource, namespace: &str) -> Result<(), Error> {
        let template = match (resource.api_version.as_str(), resource.kind.as_str()) {
            ("v1", "Pod") => json!({"spec": resource.spec}),
            ("apps/v1", "Deployment" | "DaemonSet" | "StatefulSet" | "ReplicaSet")
            | ("batch/v1", "Job") => resource
                .spec
                .get("template")
                .cloned()
                .ok_or_else(unverifiable)?,
            ("batch/v1", "CronJob") => resource
                .spec
                .pointer("/jobTemplate/spec/template")
                .cloned()
                .ok_or_else(unverifiable)?,
            ("v1", "Namespace" | "Service" | "ServiceAccount" | "ConfigMap" | "Secret")
            | (
                "rbac.authorization.k8s.io/v1",
                "Role" | "RoleBinding" | "ClusterRole" | "ClusterRoleBinding",
            )
            | ("policy/v1", "PodDisruptionBudget")
            | ("networking.k8s.io/v1", "NetworkPolicy" | "IngressClass")
            | ("scheduling.k8s.io/v1", "PriorityClass") => return Ok(()),
            (
                "admissionregistration.k8s.io/v1",
                "MutatingWebhookConfiguration" | "ValidatingWebhookConfiguration",
            ) if resource.admission.spares_workloads() => return Ok(()),
            ("apiextensions.k8s.io/v1", "CustomResourceDefinition")
                if resource
                    .spec
                    .pointer("/conversion/strategy")
                    .is_none_or(|value| value == "None") =>
            {
                return Ok(());
            }
            _ => return Err(unverifiable()),
        };
        let id = WorkloadId {
            kind: resource.kind,
            name: resource.metadata.name,
            namespace: resource
                .metadata
                .namespace
                .unwrap_or_else(|| namespace.to_owned()),
        };
        if id.name.is_empty() || id.namespace.is_empty() || self.0.insert(id, template).is_some() {
            return Err(unverifiable());
        }
        Ok(())
    }
}

pub(crate) fn admitted_pod_images(bytes: &[u8]) -> Result<BTreeSet<String>, Error> {
    let pod: Resource = serde_json::from_slice(bytes).map_err(|_| unverifiable())?;
    if pod.kind != "Pod" || pod.api_version != "v1" {
        return Err(unverifiable());
    }
    container_images(&pod.spec)
}

fn container_images(spec: &Value) -> Result<BTreeSet<String>, Error> {
    let workload = Workload::deserialize(spec).map_err(|_| unverifiable())?;
    if workload.containers.is_empty() {
        return Err(unverifiable());
    }
    let mut images = BTreeSet::new();
    for container in workload
        .containers
        .into_iter()
        .chain(workload.init_containers)
        .chain(workload.ephemeral_containers)
    {
        if !container.can_use_cache() {
            return Err(Error::new(
                ErrorCode::Unavailable,
                "Each offline infrastructure image must explicitly use imagePullPolicy: Never.",
            ));
        }
        images.insert(container.image);
    }
    Ok(images)
}

impl Container {
    fn can_use_cache(&self) -> bool {
        let image = &self.image;
        if image.is_empty()
            || image.starts_with('-')
            || !image.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'/' | b'.' | b'-' | b'_' | b':' | b'@')
            })
        {
            return false;
        }
        self.image_pull_policy.as_deref() == Some("Never")
    }
}

pub(crate) fn unverifiable() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Offline bootstrap cannot verify the effective infrastructure workloads.",
    )
}
