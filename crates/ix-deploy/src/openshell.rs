// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Namespaced access objects of the packaged `OpenShell` 0.1.9 gateway.

use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde_json::{Value, json};

use crate::operator::{Membership, canonical};
use crate::{ObjectKey, ReleaseKey};

/// Digest of the admitted openshell-0.1.9.tgz module chart, including its vendored stock subchart.
pub(crate) const PACKAGE: &str =
    "sha256:b82f2d212fdcee24319559e73faeaf638ae36429cfd8376b0ea7b1b11d22a69f";
pub(crate) const NAME: &str = "openshell";
pub(crate) const VERSION: &str = "0.1.9";
const RBAC: &str = "rbac.authorization.k8s.io";
const PEER: &str = "openshell-peer";
const SANDBOX: &str = "openshell-sandbox";

pub(crate) fn eligible(release: &ReleaseKey) -> bool {
    release.name().as_str() == NAME && release.namespace().as_str() == NAME
}

/// The pinned gateway consumes only these administrator-provisioned inputs.
#[implements("FR-19491-AC-4")]
pub(crate) fn prerequisite_secret(namespace: &str, name: &str) -> bool {
    namespace == NAME
        && matches!(
            name,
            "openshell-server-tls"
                | "openshell-client-tls"
                | "openshell-jwt-keys"
                | "openshell-credential-storage-key-encryption-key"
        )
}

fn access_name(key: &ObjectKey) -> bool {
    key.api_version() == "rbac.authorization.k8s.io/v1"
        && key.namespace().map(Namespace::as_str) == Some(NAME)
        && matches!(key.kind(), "Role" | "RoleBinding")
        && matches!(key.name(), PEER | SANDBOX)
}

fn rules(name: &str) -> Value {
    let rule = |group: &str, resources: &[&str], verbs: &[&str]| json!({"apiGroups": [group], "resources": resources, "verbs": verbs});
    if name == PEER {
        return json!([rule("", &["pods"], &["get"])]);
    }
    json!([
        rule(
            "agents.x-k8s.io",
            &["sandboxes", "sandboxes/status"],
            &[
                "create", "delete", "get", "list", "patch", "update", "watch"
            ]
        ),
        rule("", &["events"], &["get", "list", "watch"]),
        rule(
            "",
            &["pods"],
            &["create", "delete", "get", "list", "patch", "watch"]
        ),
        rule("", &["services"], &["create", "get"]),
        rule("", &["secrets"], &["create", "delete"]),
        rule(
            "networking.k8s.io",
            &["networkpolicies"],
            &["create", "get"]
        ),
    ])
}

#[implements("FR-19491-AC-4")]
pub(crate) fn membership(key: &ObjectKey, body: &Value) -> Membership {
    if !access_name(key) {
        return Membership::Unlisted;
    }
    let mut expected = if key.kind() == "Role" {
        json!({"rules": rules(key.name())})
    } else {
        json!({
            "roleRef": {"apiGroup": RBAC, "kind": "Role", "name": key.name()},
            "subjects": [{"kind": "ServiceAccount", "namespace": NAME, "name": NAME}],
        })
    };
    let Some(fields) = expected.as_object_mut() else {
        return Membership::Differs;
    };
    fields.insert("apiVersion".to_owned(), key.api_version().into());
    fields.insert("kind".to_owned(), key.kind().into());
    let mut observed = body.clone();
    let metadata = observed
        .as_object_mut()
        .and_then(|fields| fields.remove("metadata"));
    let describes = metadata
        .and_then(|value| value.as_object().cloned())
        .is_some_and(|fields| {
            fields.iter().all(|(name, value)| match name.as_str() {
                "name" | "namespace" => true,
                "labels" => value.as_object().is_some_and(|labels| {
                    labels.iter().all(|(key, value)| {
                        key.starts_with("app.kubernetes.io/")
                            || key == "helm.sh/chart" && value.as_str() == Some("helm-chart-0.1.9")
                    })
                }),
                _ => false,
            })
        });
    if describes && canonical(&observed) == canonical(&expected) {
        Membership::Exact
    } else {
        Membership::Differs
    }
}

#[implements("FR-19491-AC-4")]
pub(crate) fn is_whole<'a>(objects: impl Iterator<Item = &'a ObjectKey>) -> bool {
    matches!(objects.filter(|key| access_name(key)).count(), 0 | 4)
}

#[cfg(test)]
mod tests {
    use ix_trace_rs::trace;

    use super::*;
    use crate::grant::Grant;
    use crate::render::Binding;
    use crate::{ReleaseName, RenderMode, RenderScope};

    #[test]
    #[trace("FR-19491-AC-4")]
    fn openshell_profile_accepts_only_exact_pinned_access_objects()
    -> Result<(), Box<dyn std::error::Error>> {
        let namespace = Namespace::try_new(NAME)?;
        let release = ReleaseKey::new(ReleaseName::try_new(NAME)?, namespace.clone());
        let pinned = Grant::openshell_module(&release, PACKAGE);
        assert_eq!(pinned, Some(Grant::OpenShell));
        assert_eq!(Grant::openshell_module(&release, "sha256:unrelated"), None);
        let other = ReleaseKey::new(ReleaseName::try_new("other")?, namespace.clone());
        assert_eq!(Grant::openshell_module(&other, PACKAGE), None);

        let mut documents = Vec::new();
        for name in [PEER, SANDBOX] {
            let metadata = json!({"name":name, "namespace":NAME,
                "labels":{"helm.sh/chart":"helm-chart-0.1.9"}});
            documents.push(json!({"apiVersion":"rbac.authorization.k8s.io/v1",
                "kind":"Role", "metadata":metadata, "rules":rules(name)}));
            documents.push(json!({"apiVersion":"rbac.authorization.k8s.io/v1",
                "kind":"RoleBinding", "metadata":metadata,
                "roleRef":{"apiGroup":RBAC,"kind":"Role","name":name},
                "subjects":[{"kind":"ServiceAccount","namespace":NAME,"name":NAME}]}));
        }
        let render = |documents: &[Value], grant| {
            let mut scope = RenderScope::new(
                Binding {
                    release: release.clone(),
                    workload: Some(namespace.clone()),
                    bundled: false,
                    grant,
                },
                RenderMode::Install,
            );
            let yaml = documents
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n---\n");
            scope.collect(yaml.as_bytes())?;
            scope.require_whole_profile()
        };
        render(&documents, pinned)?;
        assert!(render(&documents, None).is_err());
        let (_, partial) = documents.split_last().ok_or("missing fixture objects")?;
        assert!(render(partial, pinned).is_err());
        for (index, field, replacement) in [
            (0, "/rules/0/verbs", json!(["get", "list"])),
            (0, "/metadata/name", json!("unrelated")),
            (0, "/metadata/namespace", json!("foreign")),
            (1, "/roleRef/kind", json!("ClusterRole")),
            (1, "/subjects/0/name", json!("default")),
            (1, "/subjects/0/namespace", json!("foreign")),
        ] {
            let mut changed = documents.clone();
            *changed
                .get_mut(index)
                .and_then(|document| document.pointer_mut(field))
                .ok_or("missing fixture field")? = replacement;
            assert!(
                render(&changed, pinned).is_err(),
                "admitted mutation of {field}"
            );
        }
        Ok(())
    }
}
