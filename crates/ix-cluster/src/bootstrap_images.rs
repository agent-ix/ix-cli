// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Offline image requirements from the exact infrastructure manifests (FR-066).

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use crate::{Error, ErrorCode};

#[derive(Deserialize)]
struct Resource {
    kind: String,
    #[serde(default)]
    spec: Value,
}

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

pub(crate) fn referenced_images(bytes: &[u8]) -> Result<BTreeSet<String>, Error> {
    let mut images = BTreeSet::new();
    for document in yaml_serde::Deserializer::from_slice(bytes) {
        let Some(resource) =
            Option::<Resource>::deserialize(document).map_err(|_| unverifiable())?
        else {
            continue;
        };
        let workload = match resource.kind.as_str() {
            "Pod" => &resource.spec,
            "Deployment" | "DaemonSet" | "StatefulSet" | "ReplicaSet" | "Job" => resource
                .spec
                .pointer("/template/spec")
                .ok_or_else(unverifiable)?,
            "CronJob" => resource
                .spec
                .pointer("/jobTemplate/spec/template/spec")
                .ok_or_else(unverifiable)?,
            "Namespace"
            | "Service"
            | "ServiceAccount"
            | "Role"
            | "RoleBinding"
            | "ClusterRole"
            | "ClusterRoleBinding"
            | "MutatingWebhookConfiguration"
            | "ValidatingWebhookConfiguration"
            | "CustomResourceDefinition"
            | "ConfigMap"
            | "Secret"
            | "PodDisruptionBudget"
            | "NetworkPolicy"
            | "APIService"
            | "PriorityClass" => continue,
            _ => return Err(unverifiable()),
        };
        let workload: Workload = Workload::deserialize(workload).map_err(|_| unverifiable())?;
        for container in workload
            .containers
            .into_iter()
            .chain(workload.init_containers)
            .chain(workload.ephemeral_containers)
        {
            if !container.can_use_cache() {
                return Err(Error::new(
                    ErrorCode::Unavailable,
                    "An infrastructure image could require a pull in offline mode.",
                ));
            }
            images.insert(container.image);
        }
    }
    if images.is_empty() {
        return Err(unverifiable());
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
        match self.image_pull_policy.as_deref() {
            Some("Never" | "IfNotPresent") => true,
            Some(_) => false,
            None => {
                image.contains('@')
                    || image
                        .rsplit('/')
                        .next()
                        .and_then(|last| last.rsplit_once(':'))
                        .is_some_and(|(_, tag)| !tag.is_empty() && tag != "latest")
            }
        }
    }
}

fn unverifiable() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Offline bootstrap cannot determine all images from an infrastructure manifest.",
    )
}
