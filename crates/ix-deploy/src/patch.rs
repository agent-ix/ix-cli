// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Compare Helm payloads with the rendered object that admits them (FR-160).

use ix_trace_rs::implements;
use serde_json::{Map, Value, json};

use crate::ReleaseKey;

const MAX_DEPTH: usize = 64;
/// Lists that a strategic merge patch joins by a key, for the admitted kinds.
///
/// The API server replaces every other list as a whole.
pub(crate) const MERGED: [(&str, &[&str]); 12] = [
    ("containers", &["name"]),
    ("initContainers", &["name"]),
    ("volumes", &["name"]),
    ("env", &["name"]),
    ("ports", &["containerPort", "port"]),
    ("volumeMounts", &["mountPath"]),
    ("volumeDevices", &["devicePath"]),
    ("imagePullSecrets", &["name"]),
    ("secrets", &["name"]),
    ("hostAliases", &["ip"]),
    ("topologySpreadConstraints", &["topologyKey"]),
    ("resourceClaims", &["name"]),
];
const SET_ORDER: &str = "$setElementOrder/";
const DELETE_PRIMITIVE: &str = "$deleteFromPrimitiveList/";
const RETAIN: &str = "$retainKeys";
const DIRECTIVE: &str = "$patch";

/// The object that Helm sends for one rendered object of a release.
pub(crate) fn helm_object(rendered: &Value, release: &ReleaseKey) -> Value {
    let mut object = rendered.clone();
    if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        for (field, additions) in [
            ("labels", json!({"app.kubernetes.io/managed-by": "Helm"})),
            (
                "annotations",
                json!({
                    "meta.helm.sh/release-name": release.name().as_str(),
                    "meta.helm.sh/release-namespace": release.namespace().as_str(),
                }),
            ),
        ] {
            let entry = metadata.entry(field).or_insert(Value::Null);
            if entry.is_null() {
                *entry = json!({});
            }
            if let (Some(entry), Value::Object(additions)) = (entry.as_object_mut(), additions) {
                entry.extend(additions);
            }
        }
    }
    object
}

/// Whether two payloads describe the same object. An explicit null is an absent field.
pub(crate) fn same_object(left: &Value, right: &Value) -> bool {
    pruned(left) == pruned(right)
}

fn pruned(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key.clone(), pruned(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(pruned).collect()),
        value => value.clone(),
    }
}

/// Whether a strategic merge patch only moves an object toward its rendered form.
///
/// Every value that it sets is rendered at the same place, and everything that it
/// removes is absent from the rendered object.
#[implements("FR-160-AC-3")]
pub(crate) fn admits_patch(patch: &Value, rendered: &Value) -> bool {
    match (patch, rendered) {
        (Value::Object(patch), Value::Object(rendered)) => {
            admits_fields(patch, rendered, MAX_DEPTH)
        }
        _ => false,
    }
}

fn admits_fields(patch: &Map<String, Value>, rendered: &Map<String, Value>, depth: usize) -> bool {
    let Some(depth) = depth.checked_sub(1) else {
        return false;
    };
    let field = |name: &str| rendered.get(name).filter(|value| !value.is_null());
    let replaces = match patch.get(DIRECTIVE).map(Value::as_str) {
        None | Some(Some("merge")) => false,
        Some(Some("replace")) => true,
        Some(_) => return false,
    };
    if replaces {
        let mut payload = patch.clone();
        payload.remove(DIRECTIVE);
        return same_object(&Value::Object(payload), &Value::Object(rendered.clone()));
    }
    patch.iter().all(|(name, value)| {
        if name == DIRECTIVE {
            true
        } else if name.starts_with(SET_ORDER) {
            // An order never adds or removes an entry.
            value.is_array()
        } else if let Some(list) = name.strip_prefix(DELETE_PRIMITIVE) {
            let kept = field(list).and_then(Value::as_array);
            value.as_array().is_some_and(|removed| {
                removed
                    .iter()
                    .all(|item| kept.is_none_or(|kept| !kept.contains(item)))
            })
        } else if name == RETAIN {
            // Helm names every field to keep, so each rendered field must be named.
            value.as_array().is_some_and(|kept| {
                rendered
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .all(|(name, _)| kept.iter().any(|item| item.as_str() == Some(name)))
            })
        } else if name.starts_with('$') {
            false
        } else {
            match (value, field(name)) {
                (Value::Null, rendered) => rendered.is_none(),
                (Value::Object(value), Some(Value::Object(rendered))) => {
                    admits_fields(value, rendered, depth)
                }
                (Value::Array(items), rendered) => {
                    admits_list(name, items, rendered.and_then(Value::as_array), depth)
                }
                (value, Some(rendered)) => value == rendered,
                (_, None) => false,
            }
        }
    })
}

fn admits_list(name: &str, items: &[Value], rendered: Option<&Vec<Value>>, depth: usize) -> bool {
    let keys = MERGED
        .iter()
        .find(|(list, _)| *list == name)
        .map(|(_, keys)| *keys);
    let whole = || {
        rendered.is_some_and(|rendered| {
            same_object(
                &Value::Array(items.to_vec()),
                &Value::Array(rendered.clone()),
            )
        })
    };
    let Some(keys) = keys else {
        return whole();
    };
    items.iter().all(|item| {
        let Some(item) = item.as_object() else {
            return false;
        };
        let Some((key, identity)) = keys.iter().find_map(|key| Some((*key, item.get(*key)?)))
        else {
            return false;
        };
        let target = rendered
            .into_iter()
            .flatten()
            .find(|entry| entry.get(key) == Some(identity))
            .and_then(Value::as_object);
        if item.get(DIRECTIVE).and_then(Value::as_str) == Some("delete") {
            return target.is_none();
        }
        target.is_some_and(|target| admits_fields(item, target, depth))
    })
}

#[cfg(test)]
mod tests {
    use ix_trace_rs::trace;
    use serde_json::json;

    use super::admits_patch;

    #[test]
    #[trace("FR-160-AC-3")]
    fn a_patch_may_only_move_an_object_toward_its_rendered_form() {
        let rendered = json!({
            "metadata": {"name": "demo", "labels": {"app": "demo"}},
            "spec": {
                "replicas": 2,
                "strategy": {"type": "Recreate"},
                "tolerations": [{"key": "a", "operator": "Exists"}],
                "template": {"spec": {
                    "securityContext": {"runAsNonRoot": true},
                    "containers": [
                        {"name": "main", "image": "demo:2", "args": ["serve", "--safe"],
                         "env": [{"name": "MODE", "value": "new"}]},
                        {"name": "side", "image": "side:1"},
                    ],
                }},
            },
        });
        let containers = |items: serde_json::Value| {
            json!({"spec": {"template": {"spec": {
                "$setElementOrder/containers": [{"name": "main"}, {"name": "side"}],
                "containers": items,
            }}}})
        };
        for admitted in [
            json!({}),
            json!({"metadata": {"labels": {"app": "demo", "former": null}}}),
            json!({"spec": {"strategy": {"$retainKeys": ["type"], "rollingUpdate": null, "type": "Recreate"}}}),
            json!({"spec": {"tolerations": [{"key": "a", "operator": "Exists"}]}}),
            json!({"metadata": {"$deleteFromPrimitiveList/finalizers": ["old"]}}),
            containers(json!([
                {"name": "main", "image": "demo:2", "env": [
                    {"name": "MODE", "value": "new", "valueFrom": null},
                    {"name": "FORMER", "$patch": "delete"},
                ]},
                {"name": "former", "$patch": "delete"},
            ])),
        ] {
            assert!(admits_patch(&admitted, &rendered), "{admitted}");
        }
        for refused in [
            json!([]),
            json!({"spec": {"replicas": 3}}),
            json!({"spec": {"replicas": null}}),
            json!({"spec": {"paused": true}}),
            json!({"spec": {"strategy": {"$retainKeys": ["rollingUpdate"]}}}),
            json!({"spec": {"strategy": {"$patch": "delete"}}}),
            json!({"spec": {"strategy": {"$patch": "replace"}}}),
            json!({"spec": {"$unknown": 1}}),
            // Whole lists cannot lose an entry or a field of an entry.
            json!({"spec": {"tolerations": []}}),
            json!({"spec": {"tolerations": [{"operator": "Exists"}]}}),
            json!({"spec": {"template": {"spec": {"securityContext": null}}}}),
            containers(json!([{"name": "main", "args": ["serve"]}])),
            containers(json!([{"name": "main", "privileged": true}])),
            containers(json!([{"name": "main", "$patch": "delete"}])),
            containers(json!([{"name": "other", "image": "other"}])),
            containers(json!([{"image": "demo:2"}])),
        ] {
            assert!(!admits_patch(&refused, &rendered), "{refused}");
        }
    }
}
