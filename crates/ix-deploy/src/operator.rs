// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exact scoped operator objects that the `auth` release may render outside its workload
//! namespace (FR-215).

use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde_json::{Value, json};

use crate::{ObjectKey, ReleaseKey};

const RBAC: &str = "rbac.authorization.k8s.io/v1";
/// Name and namespace of the only release that can carry the profile.
const RELEASE: &str = "auth";
/// Cluster role name that the auth-service chart derives from the release `auth/auth`.
const REVIEWER: &str = "auth-service-operator-234d8e2970ba";
const OPERATOR: &str = "ix-cli-admin";
const EXCHANGE: &str = "auth-service-operator-exchange";
/// Annotation that binds a token Secret to its service account.
const TOKEN_ACCOUNT: &str = "kubernetes.io/service-account.name";
/// Prefixes of the labels and annotations that carry no authority.
pub(crate) const DESCRIPTIVE: [&str; 2] = ["app.kubernetes.io/", "agent-ix.org/"];

/// One object of the profile with every field that carries authority.
struct Entry {
    api_version: &'static str,
    kind: &'static str,
    /// Namespace, or `None` for a cluster-scoped object.
    namespace: Option<&'static str>,
    name: &'static str,
    /// Every top-level field except the identity and the metadata.
    authority: Value,
}

fn account(namespace: &'static str, name: &'static str, authority: Value) -> Entry {
    Entry {
        api_version: "v1",
        kind: "ServiceAccount",
        namespace: Some(namespace),
        name,
        authority,
    }
}

/// A role with the binding of the same name and scope to one service account.
fn granted(
    namespace: Option<&'static str>,
    name: &'static str,
    rules: &Value,
    subject: (&str, &str),
) -> [Entry; 2] {
    let (role, binding) = if namespace.is_some() {
        ("Role", "RoleBinding")
    } else {
        ("ClusterRole", "ClusterRoleBinding")
    };
    let entry = |kind, authority| Entry {
        api_version: RBAC,
        kind,
        namespace,
        name,
        authority,
    };
    [
        entry(role, json!({ "rules": rules })),
        entry(
            binding,
            json!({
                "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": role, "name": name},
                "subjects": [
                    {"kind": "ServiceAccount", "namespace": subject.0, "name": subject.1},
                ],
            }),
        ),
    ]
}

/// The closed `ix-operator/1` object set of FR-215.
fn profile() -> Vec<Entry> {
    let rule = |group: &str, resource: &str, verbs: &[&str]| json!({"apiGroups": [group], "resources": [resource], "verbs": verbs});
    let named = |resource: &str, name: &str, verbs: &[&str]| {
        json!({
            "apiGroups": [""], "resources": [resource], "resourceNames": [name], "verbs": verbs,
        })
    };
    let operator = ("system", OPERATOR);
    let mut entries = vec![
        account("system", OPERATOR, json!({})),
        Entry {
            api_version: "v1",
            kind: "Secret",
            namespace: Some("system"),
            name: "ix-cli-admin-token",
            authority: json!({"type": "kubernetes.io/service-account-token"}),
        },
        account(
            RELEASE,
            EXCHANGE,
            json!({"automountServiceAccountToken": true}),
        ),
    ];
    entries.extend(granted(
        Some("system"),
        "ix-cli-operator-token",
        &json!([named("serviceaccounts/token", OPERATOR, &["create"])]),
        operator,
    ));
    entries.extend(granted(
        Some(RELEASE),
        "ix-cli-operator-proxy",
        &json!([
            named("services/proxy", "http:auth-service:80", &["create"]),
            named(
                "services/proxy",
                "http:identity:80",
                &["get", "create", "patch", "delete"]
            ),
        ]),
        operator,
    ));
    entries.extend(granted(
        None,
        REVIEWER,
        &json!([rule("authentication.k8s.io", "tokenreviews", &["create"])]),
        (RELEASE, EXCHANGE),
    ));
    entries
}

impl Entry {
    fn names(&self, key: &ObjectKey) -> bool {
        self.api_version == key.api_version()
            && self.kind == key.kind()
            && self.name == key.name()
            && self.namespace == key.namespace().map(Namespace::as_str)
    }

    /// Whether a rendered object has exactly this authority.
    fn admits(&self, body: &Value) -> bool {
        let Some(fields) = body.as_object() else {
            return false;
        };
        let authority = fields
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "apiVersion" | "kind" | "metadata"))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        canonical(&Value::Object(authority)) == canonical(&self.authority)
            && fields
                .get("metadata")
                .is_some_and(|metadata| self.describes(metadata))
    }

    /// Whether the metadata only identifies and describes the object.
    fn describes(&self, metadata: &Value) -> bool {
        let Some(fields) = metadata.as_object() else {
            return false;
        };
        let token = metadata
            .get("annotations")
            .and_then(|annotations| annotations.get(TOKEN_ACCOUNT))
            .and_then(Value::as_str);
        let bound = if self.kind == "Secret" {
            token == Some(OPERATOR)
        } else {
            token.is_none()
        };
        bound
            && fields.iter().all(|(name, value)| match name.as_str() {
                "name" => true,
                "namespace" => self.namespace.is_some(),
                "labels" | "annotations" => value.as_object().map_or(value.is_null(), |entries| {
                    entries.keys().all(|key| {
                        DESCRIPTIVE.iter().any(|prefix| key.starts_with(prefix))
                            || name == "annotations" && key == TOKEN_ACCOUNT
                    })
                }),
                _ => false,
            })
    }
}

/// Order every list. Each list of the profile objects is a set.
pub(crate) fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let mut items = items.iter().map(canonical).collect::<Vec<_>>();
            items.sort_by_cached_key(Value::to_string);
            Value::Array(items)
        }
        Value::Object(fields) => {
            let mut object = Value::Object(
                fields
                    .iter()
                    .map(|(name, value)| (name.clone(), canonical(value)))
                    .collect(),
            );
            object.sort_all_objects();
            object
        }
        value => value.clone(),
    }
}

/// Relation of one rendered object to the profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Membership {
    /// The profile does not name this object.
    Unlisted,
    /// The profile names this object, and its authority is exact.
    Exact,
    /// The profile names this object, but it has another authority.
    Differs,
}

/// Whether this release can carry the profile at all.
pub(crate) fn eligible(release: &ReleaseKey) -> bool {
    release.name().as_str() == RELEASE && release.namespace().as_str() == RELEASE
}

/// Compare one rendered object with the profile.
#[implements("FR-215-AC-1", "FR-215-AC-2")]
pub(crate) fn membership(key: &ObjectKey, body: &Value) -> Membership {
    match profile().iter().find(|entry| entry.names(key)) {
        None => Membership::Unlisted,
        Some(entry) if entry.admits(body) => Membership::Exact,
        Some(_) => Membership::Differs,
    }
}

/// Whether a render has no object of the profile, or all of them.
#[implements("FR-215-AC-3")]
pub(crate) fn is_whole<'k>(objects: impl Iterator<Item = &'k ObjectKey>) -> bool {
    let entries = profile();
    let rendered = objects
        .filter(|key| entries.iter().any(|entry| entry.names(key)))
        .count();
    rendered == 0 || rendered == entries.len()
}
