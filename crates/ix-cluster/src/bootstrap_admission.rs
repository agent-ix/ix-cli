// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bound admission evidence for offline infrastructure apply (FR-066).

use std::collections::BTreeSet;

use ix_trace_rs::implements;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};

use crate::bootstrap_images::{Workloads, admitted_pod_images, unverifiable};
use crate::cluster::{PROVIDER_LIMIT, argv};
use crate::{Cluster, Context, Error, ErrorCode, Executor};

const ADMISSION: &str = "admissionregistration.k8s.io";

impl<E: Executor> Cluster<'_, E> {
    #[implements("FR-066-AC-6")]
    pub(crate) fn check_offline_admission(&self, context: &Context) -> Result<(), Error> {
        let group: AdmissionGroup = self.admission_get(context, &format!("/apis/{ADMISSION}"))?;
        let versions: BTreeSet<_> = group
            .versions
            .iter()
            .map(|version| version.version.as_str())
            .collect();
        if group.name != ADMISSION
            || !versions.contains("v1")
            || versions
                .iter()
                .any(|version| !matches!(*version, "v1" | "v1beta1" | "v1alpha1"))
        {
            return Err(unknown_admission());
        }
        let mut observed = BTreeSet::new();
        for version in versions {
            let group_version = format!("{ADMISSION}/{version}");
            let path = format!("/apis/{group_version}");
            let list: ApiResources = self.admission_get(context, &path)?;
            if list.group_version != group_version {
                return Err(unknown_admission());
            }
            for resource in list.resources {
                match resource.name.as_str() {
                    name if name.ends_with("/status") => {}
                    webhooks @ ("mutatingwebhookconfigurations"
                    | "validatingwebhookconfigurations") => {
                        if !observed.contains(webhooks) {
                            let items: Vec<WebhookConfiguration> =
                                self.admission_items(context, &format!("{path}/{webhooks}"))?;
                            if !items.iter().all(WebhookConfiguration::spares_workloads) {
                                return Err(active_admission());
                            }
                            observed.insert(webhooks.to_owned());
                        }
                    }
                    "mutatingadmissionpolicies"
                    | "mutatingadmissionpolicybindings"
                    | "validatingadmissionpolicies"
                    | "validatingadmissionpolicybindings" => {
                        if !observed.contains(&resource.name) {
                            let items: Vec<IgnoredAny> = self
                                .admission_items(context, &format!("{path}/{}", resource.name))?;
                            if !items.is_empty() {
                                return Err(active_admission());
                            }
                            observed.insert(resource.name);
                        }
                    }
                    _ => return Err(unknown_admission()),
                }
            }
        }
        if !observed.contains("mutatingwebhookconfigurations")
            || !observed.contains("validatingwebhookconfigurations")
        {
            return Err(unknown_admission());
        }
        Ok(())
    }

    /// Every item of one admission collection.
    fn admission_items<T: DeserializeOwned>(
        &self,
        context: &Context,
        path: &str,
    ) -> Result<Vec<T>, Error> {
        let collection: AdmissionList<T> = self.admission_get(context, path)?;
        if collection
            .metadata
            .continuation
            .is_some_and(|value| !value.is_empty())
        {
            return Err(unknown_admission());
        }
        Ok(collection.items)
    }

    fn admission_get<T: DeserializeOwned>(
        &self,
        context: &Context,
        path: &str,
    ) -> Result<T, Error> {
        let reply = self.kube(
            context,
            &argv(["get", &format!("--raw={path}")]),
            &[],
            PROVIDER_LIMIT,
        );
        let bytes = offline_reply(reply, unknown_admission)?;
        serde_json::from_slice(&bytes).map_err(|_| unknown_admission())
    }

    #[implements("FR-066-AC-6")]
    pub(crate) fn effective_offline_images(
        &self,
        context: &Context,
        bytes: &[u8],
        candidate: &Workloads,
    ) -> Result<BTreeSet<String>, Error> {
        let reply = self.kube(
            context,
            &argv(["apply", "--dry-run=server", "-f", "-", "-o", "json"]),
            bytes,
            PROVIDER_LIMIT,
        );
        let namespace = context.namespace.as_deref().unwrap_or("default");
        let effective = candidate.effective(&offline_reply(reply, unverifiable)?, namespace)?;
        let mut images = candidate.images()?;
        images.extend(effective.images()?);
        for probe in effective.pod_probes() {
            let document = serde_json::to_vec(&probe).map_err(|_| unverifiable())?;
            let reply = self.kube(
                context,
                &argv(["create", "--dry-run=server", "-f", "-", "-o", "json"]),
                &document,
                PROVIDER_LIMIT,
            );
            images.extend(admitted_pod_images(&offline_reply(reply, unverifiable)?)?);
        }
        Ok(images)
    }
}

fn offline_reply(
    reply: Result<Vec<u8>, Error>,
    unverified: fn() -> Error,
) -> Result<Vec<u8>, Error> {
    reply.map_err(|error| {
        if error.code() == ErrorCode::Interrupted {
            error
        } else {
            unverified()
        }
    })
}

fn unknown_admission() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Offline bootstrap cannot verify Kubernetes admission configuration.",
    )
}

fn active_admission() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Offline bootstrap cannot verify workload behavior with active admission configuration.",
    )
}

/// The part of a webhook configuration that decides which objects its webhooks receive.
#[derive(Deserialize)]
pub(crate) struct WebhookConfiguration {
    #[serde(default)]
    webhooks: Vec<Webhook>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Webhook {
    client_config: ClientConfig,
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct ClientConfig {
    service: Option<IgnoredAny>,
    url: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    api_groups: Vec<String>,
    resources: Vec<String>,
}

impl WebhookConfiguration {
    /// Whether no webhook can receive a workload or call outside the cluster.
    #[implements("FR-066-AC-6")]
    pub(crate) fn spares_workloads(&self) -> bool {
        self.webhooks.iter().all(|webhook| {
            webhook.client_config.service.is_some()
                && webhook.client_config.url.is_none()
                && webhook.rules.iter().all(Rule::spares_workloads)
        })
    }
}

impl Rule {
    /// Only known groups pass, so a wildcard or a new group stays refused.
    fn spares_workloads(&self) -> bool {
        self.api_groups.iter().all(|group| match group.as_str() {
            "cert-manager.io" | "acme.cert-manager.io" => true,
            "networking.k8s.io" => self.resources.iter().all(|name| name == "ingresses"),
            _ => false,
        })
    }
}

#[derive(Deserialize)]
struct AdmissionGroup {
    name: String,
    versions: Vec<ApiVersion>,
}

#[derive(Deserialize)]
struct ApiVersion {
    version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiResources {
    group_version: String,
    resources: Vec<ApiResource>,
}

#[derive(Deserialize)]
struct ApiResource {
    name: String,
}

#[derive(Deserialize)]
struct AdmissionList<T> {
    metadata: ListMetadata,
    items: Vec<T>,
}

#[derive(Deserialize)]
struct ListMetadata {
    #[serde(rename = "continue")]
    continuation: Option<String>,
}
