// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Typed object access over the verified Kubernetes API (FR-109, FR-112 and FR-113).

use std::collections::BTreeSet;
use std::io::Read as _;

use ix_cluster::{ApiMethod, ApiReply, ApiRequest, KubernetesApi};
use ix_trace_rs::implements;
use serde_json::{Value, json};

use crate::error::{conflict, unavailable};
use crate::{DeployError, DeployErrorCode, ObjectVersion};

/// Longest reply that is not a watch, above the size of an `OpenAPI` document.
const MAX_REPLY: u64 = 64 * 1024 * 1024;
/// Most attempts of one write to an object that changes only its status.
pub(crate) const STATUS_ATTEMPTS: usize = 5;
const MERGE: &str = "application/merge-patch+json";

/// Requests of one invocation to its verified API.
#[derive(Clone, Copy)]
pub(crate) struct Kube<'a>(&'a dyn KubernetesApi);

/// Server capabilities that a chart can read while it renders.
pub(crate) struct Capabilities {
    pub(crate) version: String,
    pub(crate) apis: BTreeSet<String>,
}

impl<'a> Kube<'a> {
    pub(crate) const fn new(api: &'a dyn KubernetesApi) -> Self {
        Self(api)
    }

    pub(crate) const fn api(self) -> &'a dyn KubernetesApi {
        self.0
    }

    /// Read one object or list. A missing object is nothing.
    pub(crate) fn read(self, path: &str) -> Result<Option<Value>, DeployError> {
        let failure = || unavailable("The verified Kubernetes API could not be read.");
        let (status, _, bytes) = self
            .0
            .send(ApiRequest::get(path))
            .ok()
            .and_then(received)
            .ok_or_else(failure)?;
        match status {
            200 => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| failure()),
            404 => Ok(None),
            _ => Err(failure()),
        }
    }

    /// Read a list, optionally limited by a label selector.
    pub(crate) fn list(
        self,
        collection: &str,
        selector: Option<&str>,
    ) -> Result<Vec<Value>, DeployError> {
        let query = selector.map_or_else(String::new, |selector| {
            let mut query = form_urlencoded::Serializer::new("?".to_owned());
            query.append_pair("labelSelector", selector);
            query.finish()
        });
        match self
            .read(&format!("{collection}{query}"))?
            .as_mut()
            .and_then(|list| list.get_mut("items"))
        {
            Some(Value::Array(items)) => Ok(std::mem::take(items)),
            _ => Err(unavailable("The verified Kubernetes API returned no list.")),
        }
    }

    /// Create an object at an unoccupied name.
    pub(crate) fn create(self, collection: &str, body: &Value) -> Result<Value, DeployError> {
        self.write(ApiMethod::Post, collection, "application/json", body)
    }

    /// Set the given fields of exactly the observed object.
    #[implements("FR-113-AC-5")]
    pub(crate) fn merge(
        self,
        path: &str,
        change: Value,
        observed: &ObjectVersion,
    ) -> Result<Value, DeployError> {
        let change = with_version(change, observed)
            .ok_or_else(|| conflict("The conditional write has no object payload."))?;
        self.write(ApiMethod::Patch, path, MERGE, &change)
    }

    /// Delete exactly the observed object.
    pub(crate) fn delete(self, path: &str, observed: &ObjectVersion) -> Result<(), DeployError> {
        let options = delete_options(&Value::Null, observed);
        self.write(ApiMethod::Delete, path, "application/json", &options)
            .map(drop)
    }

    /// Delete the observed object unless anything but its status changed since then.
    #[implements("FR-161-AC-3")]
    pub(crate) fn remove(self, path: &str, observed: &Value) -> Result<(), DeployError> {
        let mut version =
            object_version(observed).ok_or_else(|| unavailable("A live object has no version."))?;
        let observed = content(observed);
        for _ in 0..STATUS_ATTEMPTS {
            match self.delete(path, &version) {
                Err(error) if error.code() == DeployErrorCode::Conflict => {
                    version = self.unchanged(path, &observed).ok_or(error)?;
                }
                result => return result,
            }
        }
        self.delete(path, &version)
    }

    /// Present version of an object whose content still equals the observed content.
    #[implements("FR-160-AC-4")]
    pub(crate) fn unchanged(self, path: &str, observed: &Value) -> Option<ObjectVersion> {
        let live = self.read(path).ok()??;
        if content(&live) == *observed {
            object_version(&live)
        } else {
            None
        }
    }

    fn write(
        self,
        method: ApiMethod,
        path: &str,
        format: &str,
        body: &Value,
    ) -> Result<Value, DeployError> {
        let uncertain = || {
            DeployError::new(
                DeployErrorCode::Indeterminate,
                "The Kubernetes API did not confirm a write.",
            )
        };
        let (status, _, bytes) = self
            .0
            .send(ApiRequest {
                method,
                path,
                accept: None,
                content_type: Some(format),
                body: body.to_string().as_bytes(),
            })
            .ok()
            .and_then(received)
            .ok_or_else(uncertain)?;
        match status {
            200..300 => serde_json::from_slice(&bytes).map_err(|_| uncertain()),
            404 | 409 => Err(conflict(
                "A Kubernetes object changed after its observation.",
            )),
            400..500 => Err(DeployError::new(
                DeployErrorCode::Provider,
                "The Kubernetes API refused a write.",
            )),
            _ => Err(uncertain()),
        }
    }

    /// Read the server version and every served API version and kind.
    pub(crate) fn capabilities(self) -> Result<Capabilities, DeployError> {
        let failure = || unavailable("The Kubernetes API capabilities could not be read.");
        let required = |path: &str| self.read(path)?.ok_or_else(failure);
        let version = required("/version")?
            .get("gitVersion")
            .and_then(Value::as_str)
            .ok_or_else(failure)?
            .to_owned();
        let mut groups = vec![("v1".to_owned(), "/api/v1".to_owned())];
        for served in fields(&required("/apis")?, "groups")
            .flat_map(|group| fields(group, "versions"))
            .filter_map(|version| version.get("groupVersion")?.as_str())
        {
            groups.push((served.to_owned(), format!("/apis/{served}")));
        }
        let mut apis = BTreeSet::new();
        for (group, path) in groups {
            // An aggregated API without a backend serves no kind.
            for kind in self
                .read(&path)
                .ok()
                .flatten()
                .iter()
                .flat_map(|list| fields(list, "resources"))
                .filter_map(|resource| resource.get("kind")?.as_str())
            {
                apis.insert(format!("{group}/{kind}"));
            }
            apis.insert(group);
        }
        Ok(Capabilities { version, apis })
    }
}

/// Entries of a list field, or none when the field is absent.
pub(crate) fn fields<'v>(object: &'v Value, pointer: &str) -> impl Iterator<Item = &'v Value> {
    object
        .get(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The complete reply, or nothing when it broke off or exceeds the limit.
pub(crate) fn received(reply: ApiReply) -> Option<(u16, Option<String>, Vec<u8>)> {
    let mut bytes = Vec::new();
    reply
        .body
        .take(MAX_REPLY + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (u64::try_from(bytes.len()).ok()? <= MAX_REPLY).then_some((
        reply.status,
        reply.content_type,
        bytes,
    ))
}

/// Add the observed identity and version, which the API server compares.
pub(crate) fn with_version(mut body: Value, version: &ObjectVersion) -> Option<Value> {
    let metadata = body
        .as_object_mut()?
        .entry("metadata")
        .or_insert_with(|| json!({}))
        .as_object_mut()?;
    metadata.insert("uid".to_owned(), version.uid().into());
    metadata.insert(
        "resourceVersion".to_owned(),
        version.resource_version().into(),
    );
    Some(body)
}

/// Deletion of exactly the observed object, with the propagation that Helm selected.
pub(crate) fn delete_options(requested: &Value, version: &ObjectVersion) -> Value {
    let propagation = requested
        .get("propagationPolicy")
        .and_then(Value::as_str)
        .filter(|policy| *policy == "Foreground")
        .unwrap_or("Background");
    json!({
        "apiVersion": "v1",
        "kind": "DeleteOptions",
        "propagationPolicy": propagation,
        "preconditions": {
            "uid": version.uid(),
            "resourceVersion": version.resource_version(),
        },
    })
}

/// Object without the fields that controllers update while its content stays.
pub(crate) fn content(object: &Value) -> Value {
    let mut object = object.clone();
    if let Some(fields) = object.as_object_mut() {
        fields.remove("status");
    }
    if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.remove("resourceVersion");
        metadata.remove("managedFields");
    }
    object
}

pub(crate) fn object_version(object: &Value) -> Option<ObjectVersion> {
    let field = |name| object.pointer(name)?.as_str().map(str::to_owned);
    ObjectVersion::try_new(field("/metadata/uid")?, field("/metadata/resourceVersion")?).ok()
}

/// Whether a Job reports the named terminal condition.
pub(crate) fn job_state(job: &Value, state: &str) -> bool {
    job.pointer("/status/conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|condition| {
            condition.get("type").and_then(Value::as_str) == Some(state)
                && condition.get("status").and_then(Value::as_str) == Some("True")
        })
}
