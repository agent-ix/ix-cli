// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Join the observed Kubernetes objects into apps.
//!
//! The decoded shapes name only the fields that the report uses, so environment values and
//! annotations other than the release name are never held.

use std::collections::{BTreeMap, BTreeSet};

use ix_trace_rs::implements;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{Address, App, Image, Observed, UnreadableReason, Volume};
use crate::status::Response;
use crate::workload::{current_pods, progress, terminal_reason};
use crate::{NotStatedReason, ReleaseDegraded, ReleaseState, ReleaseUnknown};

const RELEASE: &str = "meta.helm.sh/release-name";
const INSTANCE: &str = "app.kubernetes.io/instance";
const CHART: &str = "helm.sh/chart";

/// The objects of one list, or why they were not read.
type Listed<T> = Result<Vec<T>, UnreadableReason>;

pub(super) struct Responses {
    pub(super) workloads: Listed<Value>,
    pub(super) replica_sets: Listed<Value>,
    pub(super) pods: Listed<Value>,
    pub(super) claims: Listed<Value>,
    pub(super) services: Listed<Value>,
    pub(super) ingresses: Listed<Value>,
}

pub(super) fn decoded(response: Response) -> Listed<Value> {
    let bytes = response.map_err(|_| UnreadableReason::QueryFailed)?;
    serde_json::from_slice::<List>(&bytes)
        .map(|list| list.items)
        .map_err(|_| UnreadableReason::Malformed)
}

/// One object with the members that the report uses.
///
/// The rollout rules read `value`, which the report never contains.
struct Object<'a, T> {
    value: &'a Value,
    typed: T,
}

fn typed<T: DeserializeOwned>(listed: &Listed<Value>) -> Listed<Object<'_, T>> {
    listed
        .as_ref()
        .map_err(|reason| *reason)?
        .iter()
        .map(|value| T::deserialize(value).map(|typed| Object { value, typed }))
        .collect::<Result<_, _>>()
        .map_err(|_| UnreadableReason::Malformed)
}

pub(super) fn apps(responses: &Responses) -> Observed<Vec<App>> {
    let workloads: Vec<Object<'_, Workload>> = match typed(&responses.workloads) {
        Ok(workloads) => workloads,
        Err(reason) => return Observed::Unreadable { reason },
    };
    let replica_sets: Listed<Object<'_, ReplicaSet>> = typed(&responses.replica_sets);
    let pods: Listed<Object<'_, Pod>> = typed(&responses.pods);
    let claims: Listed<Object<'_, Claim>> = typed(&responses.claims);
    let services: Listed<Object<'_, Service>> = typed(&responses.services);
    let ingresses: Listed<Object<'_, Ingress>> = typed(&responses.ingresses);
    let mut grouped = BTreeMap::<(&str, &str), Vec<&Object<'_, Workload>>>::new();
    for workload in &workloads {
        let metadata = &workload.typed.metadata;
        grouped
            .entry((&metadata.namespace, app_name(metadata)))
            .or_default()
            .push(workload);
    }
    let value = grouped
        .into_iter()
        .map(|((namespace, name), objects)| {
            let members: Vec<_> = objects.iter().map(|object| &object.typed).collect();
            let own = pods.as_ref().map_err(|reason| *reason).map(|pods| {
                pods.iter()
                    .map(|pod| &pod.typed)
                    .filter(|pod| members.iter().any(|member| member.selects(&pod.metadata)))
                    .collect::<Vec<_>>()
            });
            App {
                name: name.to_owned(),
                namespace: namespace.to_owned(),
                state: combined(
                    objects
                        .iter()
                        .map(|workload| state(workload, &replica_sets, &pods)),
                ),
                version: version(name, &members),
                images: images(&members, &own),
                volumes: volumes(namespace, &members, &own, &claims),
                addresses: addresses(namespace, &members, &services, &ingresses),
            }
        })
        .collect();
    Observed::Read { value }
}

const fn degraded(reason: ReleaseDegraded) -> ReleaseState {
    ReleaseState::Degraded { reason }
}

const UNREADABLE: ReleaseState = ReleaseState::Unknown {
    reason: ReleaseUnknown::Unreadable,
};

/// The state that one workload proves, by the rules of the rollout wait.
#[implements("FR-210-AC-6")]
fn state(
    workload: &Object<'_, Workload>,
    replica_sets: &Listed<Object<'_, ReplicaSet>>,
    pods: &Listed<Object<'_, Pod>>,
) -> ReleaseState {
    let (value, workload) = (workload.value, &workload.typed);
    if value.get("status").is_none() {
        return UNREADABLE;
    }
    let progress = progress(value);
    if progress.finished {
        return if progress.total == 0 {
            degraded(ReleaseDegraded::ScaledToZero)
        } else {
            ReleaseState::Ready {}
        };
    }
    // The controller can name a failure itself, without its pods.
    if terminal_reason(value, &[]).is_some() {
        return degraded(ReleaseDegraded::WorkloadFailed);
    }
    let sets: &[_] = match (workload.kind, replica_sets) {
        (Kind::Deployment, Err(_)) => return UNREADABLE,
        (Kind::Deployment, Ok(sets)) => sets,
        (Kind::StatefulSet | Kind::DaemonSet, _) => &[],
    };
    let Ok(pods) = pods else {
        return UNREADABLE;
    };
    let current = current_pods(
        value,
        sets.iter()
            .filter(|set| workload.selects(&set.typed.metadata))
            .map(|set| set.value),
        pods.iter()
            .filter(|pod| workload.selects(&pod.typed.metadata))
            .map(|pod| pod.value),
    );
    degraded(if terminal_reason(value, &current).is_some() {
        ReleaseDegraded::WorkloadFailed
    } else {
        ReleaseDegraded::WorkloadPending
    })
}

/// The state of an app is its worst workload. Only an app without a wanted replica is at zero.
fn combined(states: impl Iterator<Item = ReleaseState>) -> ReleaseState {
    let rank = |state: &ReleaseState| match state {
        ReleaseState::Degraded {
            reason: ReleaseDegraded::WorkloadFailed,
        } => 4,
        ReleaseState::Unknown { .. } => 3,
        ReleaseState::Degraded {
            reason: ReleaseDegraded::WorkloadPending,
        } => 2,
        ReleaseState::Ready {} => 1,
        ReleaseState::Degraded {
            reason: ReleaseDegraded::ScaledToZero,
        } => 0,
    };
    states.max_by_key(rank).unwrap_or(UNREADABLE)
}

/// The one value that the objects state.
fn single<'a>(values: impl IntoIterator<Item = &'a str>) -> Observed<String> {
    let mut values = values.into_iter().collect::<BTreeSet<_>>().into_iter();
    let reason = match (values.next(), values.next()) {
        (Some(value), None) => {
            return Observed::Read {
                value: value.to_owned(),
            };
        }
        (None, _) => NotStatedReason::NotReported,
        (Some(_), Some(_)) => NotStatedReason::Ambiguous,
    };
    Observed::NotStated { reason }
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
    single(
        charts
            .iter()
            .filter(|(chart, _)| !own || *chart == name)
            .map(|(_, version)| *version),
    )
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
    single(
        pods.iter()
            .filter(|pod| {
                pod.spec
                    .containers
                    .iter()
                    .any(|own| own.name == container && own.image == reference)
            })
            .flat_map(|pod| &pod.status.container_statuses)
            .filter(|status| status.name == container)
            .filter_map(|status| status.image_id.split_once('@').map(|(_, digest)| digest)),
    )
}

fn volumes(
    namespace: &str,
    members: &[&Workload],
    pods: &Result<Vec<&Pod>, UnreadableReason>,
    claims: &Listed<Object<'_, Claim>>,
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
            let found = claims.as_ref().map_err(|reason| *reason).map(|claims| {
                claims.iter().map(|claim| &claim.typed).find(|claim| {
                    claim.metadata.namespace == namespace && claim.metadata.name == name
                })
            });
            Volume {
                claim: name.to_owned(),
                phase: stated(found.map(|claim| claim?.status.phase.as_ref())),
                capacity: stated(found.map(|claim| claim?.status.capacity.get("storage"))),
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
        Ok(None) => Observed::NotStated {
            reason: NotStatedReason::NotReported,
        },
        Err(reason) => Observed::Unreadable { reason },
    }
}

fn addresses(
    namespace: &str,
    members: &[&Workload],
    services: &Listed<Object<'_, Service>>,
    ingresses: &Listed<Object<'_, Ingress>>,
) -> Observed<Vec<Address>> {
    let (services, ingresses) = match (services, ingresses) {
        (Ok(services), Ok(ingresses)) => (services, ingresses),
        (Err(reason), _) | (_, Err(reason)) => {
            return Observed::Unreadable { reason: *reason };
        }
    };
    let own: Vec<&Service> = services
        .iter()
        .map(|service| &service.typed)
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
        .map(|ingress| &ingress.typed)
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
struct List {
    items: Vec<Value>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Metadata {
    name: String,
    namespace: String,
    labels: BTreeMap<String, String>,
    annotations: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Workload {
    kind: Kind,
    metadata: Metadata,
    spec: WorkloadSpec,
}

#[derive(Deserialize)]
struct ReplicaSet {
    metadata: Metadata,
}

#[derive(Clone, Copy, Deserialize)]
enum Kind {
    Deployment,
    StatefulSet,
    DaemonSet,
}

impl Workload {
    /// Whether `object` is a pod or replica set of this workload.
    fn selects(&self, object: &Metadata) -> bool {
        let selector = &self.spec.selector.match_labels;
        object.namespace == self.metadata.namespace
            && !selector.is_empty()
            && contains(&object.labels, selector)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkloadSpec {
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
