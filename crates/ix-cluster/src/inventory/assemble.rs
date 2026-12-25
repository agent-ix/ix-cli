// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Join the observed Kubernetes objects into apps.
//!
//! The decoded shapes name only the fields that the report uses, so environment values and
//! annotations other than the release name are never held.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{Address, App, AppHealth, Image, Observed, UnreadableReason, Volume};

const RELEASE: &str = "meta.helm.sh/release-name";
const INSTANCE: &str = "app.kubernetes.io/instance";
const CHART: &str = "helm.sh/chart";

pub(super) type Response = Result<Vec<u8>, UnreadableReason>;

pub(super) struct Responses {
    pub(super) workloads: Response,
    pub(super) pods: Response,
    pub(super) claims: Response,
    pub(super) services: Response,
    pub(super) ingresses: Response,
}

type Listed<T> = Result<Vec<T>, UnreadableReason>;

fn list<T: DeserializeOwned>(response: &Response) -> Listed<T> {
    let bytes = response.as_ref().map_err(|reason| *reason)?;
    serde_json::from_slice::<List<T>>(bytes)
        .map(|list| list.items)
        .map_err(|_| UnreadableReason::Malformed)
}

pub(super) fn apps(responses: &Responses) -> Observed<Vec<App>> {
    let workloads: Listed<Workload> = list(&responses.workloads);
    let workloads = match workloads {
        Ok(workloads) => workloads,
        Err(reason) => return Observed::Unreadable { reason },
    };
    let pods: Listed<Pod> = list(&responses.pods);
    let claims: Listed<Claim> = list(&responses.claims);
    let services: Listed<Service> = list(&responses.services);
    let ingresses: Listed<Ingress> = list(&responses.ingresses);
    let mut grouped = BTreeMap::<(&str, &str), Vec<&Workload>>::new();
    for workload in &workloads {
        grouped
            .entry((&workload.metadata.namespace, app_name(&workload.metadata)))
            .or_default()
            .push(workload);
    }
    let value = grouped
        .into_iter()
        .map(|((namespace, name), members)| {
            let own = pods.as_ref().map_err(|reason| *reason).map(|pods| {
                pods.iter()
                    .filter(|pod| {
                        pod.metadata.namespace == namespace
                            && members.iter().any(|member| member.selects(&pod.metadata))
                    })
                    .collect::<Vec<_>>()
            });
            App {
                name: name.to_owned(),
                namespace: namespace.to_owned(),
                version: version(name, &members),
                images: images(&members, &own),
                health: health(&members),
                volumes: volumes(namespace, &members, &own, &claims),
                addresses: addresses(namespace, &members, &services, &ingresses),
            }
        })
        .collect();
    Observed::Read { value }
}

fn app_name(metadata: &Metadata) -> &str {
    metadata
        .annotations
        .get(RELEASE)
        .or_else(|| metadata.labels.get(INSTANCE))
        .unwrap_or(&metadata.name)
}

/// The chart named like the app decides; otherwise the workloads must agree.
fn version(name: &str, members: &[&Workload]) -> Observed<String> {
    let charts: Vec<(&str, &str)> = members
        .iter()
        .filter_map(|member| member.metadata.labels.get(CHART))
        .filter_map(|label| split_chart(label))
        .collect();
    let own = charts.iter().any(|(chart, _)| *chart == name);
    let versions: BTreeSet<&str> = charts
        .iter()
        .filter(|(chart, _)| !own || *chart == name)
        .map(|(_, version)| *version)
        .collect();
    let mut versions = versions.into_iter();
    match (versions.next(), versions.next()) {
        (Some(version), None) => Observed::Read {
            value: version.to_owned(),
        },
        (None, _) => Observed::Unreadable {
            reason: UnreadableReason::NotReported,
        },
        (Some(_), Some(_)) => Observed::Unreadable {
            reason: UnreadableReason::Ambiguous,
        },
    }
}

/// Split a `name-version` chart label. Helm writes `+` of a version as `_`.
fn split_chart(label: &str) -> Option<(&str, &str)> {
    label.match_indices('-').find_map(|(at, _)| {
        let (name, rest) = label.split_at_checked(at)?;
        let version = rest.strip_prefix('-')?;
        version
            .starts_with(|first: char| first.is_ascii_digit())
            .then_some((name, version))
    })
}

fn images(members: &[&Workload], pods: &Result<Vec<&Pod>, UnreadableReason>) -> Vec<Image> {
    let references: BTreeSet<(&str, &str)> = members
        .iter()
        .flat_map(|member| &member.spec.template.spec.containers)
        .map(|container| (container.image.as_str(), container.name.as_str()))
        .collect();
    let mut images: Vec<Image> = references
        .into_iter()
        .map(|(reference, container)| Image {
            reference: reference.to_owned(),
            digest: digest(reference, container, pods),
        })
        .collect();
    images.dedup();
    images
}

fn digest(
    reference: &str,
    container: &str,
    pods: &Result<Vec<&Pod>, UnreadableReason>,
) -> Observed<String> {
    let pods = match pods {
        Ok(pods) => pods,
        Err(reason) => return Observed::Unreadable { reason: *reason },
    };
    // Only a pod that runs the template reference states its digest.
    let digests: BTreeSet<&str> = pods
        .iter()
        .filter(|pod| {
            pod.spec
                .containers
                .iter()
                .any(|own| own.name == container && own.image == reference)
        })
        .flat_map(|pod| &pod.status.container_statuses)
        .filter(|status| status.name == container)
        .filter_map(|status| status.image_id.split_once('@').map(|(_, digest)| digest))
        .collect();
    let mut digests = digests.into_iter();
    match (digests.next(), digests.next()) {
        (Some(digest), None) => Observed::Read {
            value: digest.to_owned(),
        },
        (None, _) => Observed::Unreadable {
            reason: UnreadableReason::NotReported,
        },
        (Some(_), Some(_)) => Observed::Unreadable {
            reason: UnreadableReason::Ambiguous,
        },
    }
}

fn health(members: &[&Workload]) -> AppHealth {
    let states: Vec<_> = members.iter().map(|member| member.health()).collect();
    if states.contains(&AppHealth::Degraded) {
        AppHealth::Degraded
    } else if states.contains(&AppHealth::Unknown) {
        AppHealth::Unknown
    } else if states.contains(&AppHealth::Healthy) {
        AppHealth::Healthy
    } else {
        AppHealth::Stopped
    }
}

fn volumes(
    namespace: &str,
    members: &[&Workload],
    pods: &Result<Vec<&Pod>, UnreadableReason>,
    claims: &Listed<Claim>,
) -> Observed<Vec<Volume>> {
    // Stateful sets name their claims only on the pods.
    let pods = match pods {
        Ok(pods) => pods,
        Err(reason) => return Observed::Unreadable { reason: *reason },
    };
    let names: BTreeSet<&str> = members
        .iter()
        .flat_map(|member| &member.spec.template.spec.volumes)
        .chain(pods.iter().flat_map(|pod| &pod.spec.volumes))
        .filter_map(|volume| volume.persistent_volume_claim.as_ref())
        .map(|claim| claim.claim_name.as_str())
        .collect();
    let value = names
        .into_iter()
        .map(|name| {
            let found = claims
                .as_ref()
                .map_err(|reason| *reason)
                .and_then(|claims| {
                    claims
                        .iter()
                        .find(|claim| {
                            claim.metadata.namespace == namespace && claim.metadata.name == name
                        })
                        .ok_or(UnreadableReason::NotReported)
                });
            Volume {
                claim: name.to_owned(),
                phase: stated(found.map(|claim| claim.status.phase.as_ref())),
                capacity: stated(found.map(|claim| claim.status.capacity.get("storage"))),
            }
        })
        .collect();
    Observed::Read { value }
}

fn stated(found: Result<Option<&String>, UnreadableReason>) -> Observed<String> {
    match found {
        Ok(Some(value)) => Observed::Read {
            value: value.clone(),
        },
        Ok(None) => Observed::Unreadable {
            reason: UnreadableReason::NotReported,
        },
        Err(reason) => Observed::Unreadable { reason },
    }
}

fn addresses(
    namespace: &str,
    members: &[&Workload],
    services: &Listed<Service>,
    ingresses: &Listed<Ingress>,
) -> Observed<Vec<Address>> {
    let (services, ingresses) = match (services, ingresses) {
        (Ok(services), Ok(ingresses)) => (services, ingresses),
        (Err(reason), _) | (_, Err(reason)) => {
            return Observed::Unreadable { reason: *reason };
        }
    };
    let own: Vec<&Service> = services
        .iter()
        .filter(|service| {
            service.metadata.namespace == namespace
                && !service.spec.selector.is_empty()
                && members.iter().any(|member| {
                    contains(
                        &member.spec.template.metadata.labels,
                        &service.spec.selector,
                    )
                })
        })
        .collect();
    let mut found = BTreeSet::new();
    for service in &own {
        found.extend(service.spec.ports.iter().map(|port| Address::Service {
            name: service.metadata.name.clone(),
            port: port.port,
        }));
    }
    for rule in ingresses
        .iter()
        .filter(|ingress| ingress.metadata.namespace == namespace)
        .flat_map(|ingress| &ingress.spec.rules)
    {
        let routed = rule.http.iter().flat_map(|http| &http.paths).any(|path| {
            path.backend
                .service
                .as_ref()
                .is_some_and(|backend| own.iter().any(|own| own.metadata.name == backend.name))
        });
        if let Some(host) = rule.host.as_ref().filter(|_| routed) {
            found.insert(Address::Ingress { host: host.clone() });
        }
    }
    Observed::Read {
        value: found.into_iter().collect(),
    }
}

fn contains(labels: &BTreeMap<String, String>, selector: &BTreeMap<String, String>) -> bool {
    selector
        .iter()
        .all(|(key, value)| labels.get(key) == Some(value))
}

#[derive(Deserialize)]
struct List<T> {
    items: Vec<T>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Metadata {
    name: String,
    namespace: String,
    labels: BTreeMap<String, String>,
    annotations: BTreeMap<String, String>,
    generation: u64,
}

#[derive(Deserialize)]
struct Workload {
    kind: Kind,
    metadata: Metadata,
    spec: WorkloadSpec,
    status: Option<WorkloadStatus>,
}

#[derive(Clone, Copy, Deserialize)]
enum Kind {
    Deployment,
    StatefulSet,
    DaemonSet,
}

impl Workload {
    fn selects(&self, pod: &Metadata) -> bool {
        let selector = &self.spec.selector.match_labels;
        !selector.is_empty() && contains(&pod.labels, selector)
    }

    fn health(&self) -> AppHealth {
        let Some(status) = &self.status else {
            return AppHealth::Unknown;
        };
        let (wanted, ready) = match self.kind {
            Kind::DaemonSet => (status.desired_number_scheduled, Some(status.number_ready)),
            Kind::Deployment | Kind::StatefulSet => (
                Some(self.spec.replicas.unwrap_or(1)),
                Some(status.ready_replicas),
            ),
        };
        match (wanted, ready) {
            (Some(_), _) if status.observed_generation < self.metadata.generation => {
                AppHealth::Degraded
            }
            (Some(0), _) => AppHealth::Stopped,
            (Some(wanted), Some(ready)) if ready >= wanted => AppHealth::Healthy,
            (Some(_), Some(_)) => AppHealth::Degraded,
            (None, _) | (_, None) => AppHealth::Unknown,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkloadSpec {
    replicas: Option<u64>,
    #[serde(default)]
    selector: Selector,
    template: Template,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Selector {
    match_labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Template {
    #[serde(default)]
    metadata: Metadata,
    spec: PodSpec,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct WorkloadStatus {
    observed_generation: u64,
    ready_replicas: u64,
    desired_number_scheduled: Option<u64>,
    number_ready: u64,
}

#[derive(Deserialize)]
struct PodSpec {
    #[serde(default)]
    containers: Vec<Container>,
    #[serde(default)]
    volumes: Vec<PodVolume>,
}

#[derive(Deserialize)]
struct Container {
    name: String,
    image: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodVolume {
    persistent_volume_claim: Option<ClaimSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaimSource {
    claim_name: String,
}

#[derive(Deserialize)]
struct Pod {
    metadata: Metadata,
    spec: PodSpec,
    #[serde(default)]
    status: PodStatus,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PodStatus {
    container_statuses: Vec<ContainerStatus>,
}

#[derive(Deserialize)]
struct ContainerStatus {
    name: String,
    #[serde(default, rename = "imageID")]
    image_id: String,
}

#[derive(Deserialize)]
struct Claim {
    metadata: Metadata,
    #[serde(default)]
    status: ClaimStatus,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClaimStatus {
    phase: Option<String>,
    capacity: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Service {
    metadata: Metadata,
    spec: ServiceSpec,
}

#[derive(Deserialize)]
struct ServiceSpec {
    #[serde(default)]
    selector: BTreeMap<String, String>,
    #[serde(default)]
    ports: Vec<ServicePort>,
}

#[derive(Deserialize)]
struct ServicePort {
    port: u16,
}

#[derive(Deserialize)]
struct Ingress {
    metadata: Metadata,
    spec: IngressSpec,
}

#[derive(Deserialize)]
struct IngressSpec {
    #[serde(default)]
    rules: Vec<IngressRule>,
}

#[derive(Deserialize)]
struct IngressRule {
    host: Option<String>,
    http: Option<IngressHttp>,
}

#[derive(Deserialize)]
struct IngressHttp {
    paths: Vec<IngressPath>,
}

#[derive(Deserialize)]
struct IngressPath {
    backend: IngressBackend,
}

#[derive(Deserialize)]
struct IngressBackend {
    service: Option<IngressService>,
}

#[derive(Deserialize)]
struct IngressService {
    name: String,
}

#[cfg(test)]
#[path = "assemble_tests.rs"]
mod tests;
