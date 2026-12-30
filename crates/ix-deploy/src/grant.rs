// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Objects that a named release may render outside its workload namespace (FR-215 and FR-217).

use ix_trace_rs::implements;
use serde_json::{Map, Value, json};

use crate::error::conflict;
use crate::openshell;
use crate::operator::{self, DESCRIPTIVE, Membership};
use crate::{DeployError, ObjectKey, ReleaseKey};

/// Namespace of the default data and build releases.
const PLATFORM: &str = "platform";
/// Namespaces whose services read the copied PostgreSQL password.
const CONSUMERS: [&str; 2] = ["auth", "apps"];
const POSTGRES_KEYS: [&str; 3] = ["POSTGRES_DB", "POSTGRES_PASSWORD", "POSTGRES_USER"];
/// Name and node directory of each package volume.
const NPM: (&str, &str) = ("npm-storage-pv", "/mnt/npm-storage");
const PYPI: (&str, &str) = ("pypi-storage-pv", "/mnt/pypi-storage");

/// Objects that a release may hold beside its workload namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Grant {
    /// The scoped operator profile of FR-215.
    Operator,
    /// The pinned namespaced `OpenShell` gateway roles of FR-19491.
    OpenShell,
    /// Copies of the PostgreSQL Secret (FR-217).
    PostgresCopies,
    /// These node volumes (FR-217).
    Volumes(&'static [(&'static str, &'static str)]),
}

impl Grant {
    #[implements("FR-19491-AC-4")]
    pub(crate) fn openshell_module(release: &ReleaseKey, digest: &str) -> Option<Self> {
        (openshell::eligible(release) && digest == openshell::PACKAGE).then_some(Self::OpenShell)
    }

    #[implements("FR-19491-AC-4")]
    pub(crate) fn recorded(
        release: &ReleaseKey,
        chart: Option<&str>,
        version: Option<&str>,
    ) -> Option<Self> {
        if openshell::eligible(release)
            && chart == Some(openshell::NAME)
            && version == Some(openshell::VERSION)
        {
            return Some(Self::OpenShell);
        }
        Self::of(release)
    }

    /// The capability that a release name can carry.
    ///
    /// A planned release also needs a first-party chart. A recorded one needs only its name,
    /// so that a halt can remove its objects.
    #[implements("FR-217-AC-3")]
    pub(crate) fn of(release: &ReleaseKey) -> Option<Self> {
        if operator::eligible(release) {
            return Some(Self::Operator);
        }
        if release.namespace().as_str() != PLATFORM {
            return None;
        }
        match release.name().as_str() {
            "data" | "postgres" => Some(Self::PostgresCopies),
            "build" => Some(Self::Volumes(&[NPM, PYPI])),
            "npm-proxy" => Some(Self::Volumes(&[NPM])),
            "pypi-proxy" => Some(Self::Volumes(&[PYPI])),
            _ => None,
        }
    }

    /// Compare one rendered object with the objects of this capability.
    #[implements("FR-217-AC-1", "FR-217-AC-2")]
    pub(crate) fn membership(self, key: &ObjectKey, body: &Value) -> Membership {
        let exact = match self {
            Self::Operator => return operator::membership(key, body),
            Self::OpenShell => return openshell::membership(key, body),
            Self::PostgresCopies => {
                let copy = key.kind() == "Secret"
                    && key.name() == "postgres-secret"
                    && key
                        .namespace()
                        .is_some_and(|namespace| CONSUMERS.contains(&namespace.as_str()));
                if !copy {
                    return Membership::Unlisted;
                }
                is_postgres_copy(body)
            }
            Self::Volumes(volumes) => {
                let volume = volumes
                    .iter()
                    .find(|(name, _)| key.kind() == "PersistentVolume" && key.name() == *name);
                let Some((_, directory)) = volume else {
                    return Membership::Unlisted;
                };
                is_node_volume(body, directory)
            }
        };
        if exact && describes(body, key.namespace().is_some()) {
            Membership::Exact
        } else {
            Membership::Differs
        }
    }

    /// Refusal of a listed object with another content.
    pub(crate) fn differs(self) -> DeployError {
        conflict(match self {
            Self::Operator => "The auth chart changes an object of the scoped operator profile.",
            Self::OpenShell => {
                "The OpenShell chart changes an object of its namespaced access profile."
            }
            Self::PostgresCopies | Self::Volumes(_) => {
                "A default chart changes an object that it may share outside its namespace."
            }
        })
    }
}

/// Fields of an object other than its identity and metadata.
fn content(body: &Value) -> Map<String, Value> {
    let mut fields = body.as_object().cloned().unwrap_or_default();
    for name in ["apiVersion", "kind", "metadata"] {
        fields.remove(name);
    }
    fields
}

fn is_postgres_copy(body: &Value) -> bool {
    let mut fields = content(body);
    let text = fields.remove("stringData");
    let keys = text.as_ref().and_then(Value::as_object);
    keys.is_some_and(|entries| {
        entries.len() == POSTGRES_KEYS.len()
            && POSTGRES_KEYS
                .iter()
                .all(|key| entries.get(*key).is_some_and(Value::is_string))
    }) && Value::Object(fields) == json!({"type": "Opaque"})
}

fn is_node_volume(body: &Value, directory: &str) -> bool {
    // The operator chooses only the amount of storage.
    let amount = body.pointer("/spec/capacity/storage");
    amount.is_some_and(Value::is_string)
        && Value::Object(content(body))
            == json!({"spec": {
                "capacity": {"storage": amount},
                "accessModes": ["ReadWriteOnce"],
                "persistentVolumeReclaimPolicy": "Retain",
                "storageClassName": "",
                "hostPath": {"path": directory, "type": "DirectoryOrCreate"},
            }})
}

/// Whether the metadata only identifies and describes the object.
fn describes(body: &Value, namespaced: bool) -> bool {
    body.get("metadata")
        .and_then(Value::as_object)
        .is_some_and(|fields| {
            fields.iter().all(|(name, value)| match name.as_str() {
                "name" => true,
                "namespace" => namespaced,
                "labels" | "annotations" => value.as_object().map_or(value.is_null(), |entries| {
                    entries
                        .keys()
                        .all(|key| DESCRIPTIVE.iter().any(|prefix| key.starts_with(prefix)))
                }),
                _ => false,
            })
        })
}
