// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! In-memory Kubernetes API with the write semantics that the gate relies on.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ix_cluster::{ApiMethod, ApiReply, ApiRequest, KubernetesApi};
use serde_json::{Map, Value, json};

use crate::effects::{CLUSTER_KINDS, KINDS};
use crate::patch::MERGED;

/// Kinds that the cluster serves beside the kinds that a chart may render.
const OTHERS: [(&str, &str, &str); 4] = [
    ("v1", "Pod", "pods"),
    ("v1", "Namespace", "namespaces"),
    ("v1", "PersistentVolume", "persistentvolumes"),
    ("apps/v1", "ReplicaSet", "replicasets"),
];
const WATCH_LIMIT: Duration = Duration::from_millis(500);

type Interference = Box<dyn FnMut(&str, &mut State) + Send>;

#[derive(Default)]
pub struct State {
    version: u64,
    objects: BTreeMap<String, Value>,
    events: Vec<Event>,
    /// Verb and path of every request, in order.
    requests: Vec<String>,
    /// Updates and deletes without a complete precondition.
    pub unguarded: Vec<String>,
    /// Terminal condition of a Job, `Complete` unless named here.
    pub jobs: BTreeMap<String, &'static str>,
    /// Workloads whose controller never finishes a rollout.
    pub stalled: BTreeSet<String>,
    /// Paths whose reads fail with a server error.
    pub unreadable: BTreeSet<String>,
    /// Runs before each request with its verb and path.
    pub interference: Option<Interference>,
}

#[derive(Clone)]
struct Event {
    version: u64,
    kind: &'static str,
    path: String,
    object: Value,
}

impl State {
    fn stamp(&mut self, path: &str, object: &mut Value, kind: &'static str) {
        self.version += 1;
        if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
            metadata.insert(
                "resourceVersion".to_owned(),
                self.version.to_string().into(),
            );
        }
        self.events.push(Event {
            version: self.version,
            kind,
            path: path.to_owned(),
            object: object.clone(),
        });
    }

    /// Store a new object as another writer, or as an admitted create.
    pub fn insert(&mut self, path: &str, mut object: Value) -> Value {
        let uid = format!("uid-{}", self.version + 1);
        if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
            metadata.insert("uid".to_owned(), uid.into());
            metadata.insert("generation".to_owned(), 1.into());
            metadata.insert(
                "creationTimestamp".to_owned(),
                "2026-01-01T00:00:00Z".into(),
            );
            if let Some((_, rest)) = path.split_once("/namespaces/")
                && let Some((namespace, _)) = rest.split_once('/')
            {
                metadata.insert("namespace".to_owned(), namespace.into());
            }
        }
        self.reconcile(&mut object);
        self.stamp(path, &mut object, "ADDED");
        self.objects.insert(path.to_owned(), object.clone());
        object
    }

    /// Change a stored object under its present identity.
    pub fn update(&mut self, path: &str, change: impl FnOnce(&mut Value)) {
        if let Some(mut object) = self.objects.remove(path) {
            change(&mut object);
            self.stamp(path, &mut object, "MODIFIED");
            self.objects.insert(path.to_owned(), object);
        }
    }

    pub fn remove(&mut self, path: &str) -> Option<Value> {
        let mut object = self.objects.remove(path)?;
        self.stamp(path, &mut object, "DELETED");
        Some(object)
    }

    pub fn get(&self, path: &str) -> Option<&Value> {
        self.objects.get(path)
    }

    /// Paths of the stored objects outside Helm's revision storage.
    pub fn paths(&self) -> Vec<&str> {
        self.objects
            .keys()
            .map(String::as_str)
            .filter(|path| !path.contains("/sh.helm.release"))
            .collect()
    }

    /// What the cluster controllers do at once after a write.
    fn reconcile(&self, object: &mut Value) {
        let text = |pointer: &str| {
            object
                .pointer(pointer)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let name = text("/metadata/name");
        let generation = object.pointer("/metadata/generation").cloned();
        let status = match text("/kind").as_str() {
            "Job" => {
                let state = self.jobs.get(&name).copied().unwrap_or("Complete");
                json!({
                    "conditions": [{"type": state, "status": "True"}],
                    "succeeded": u8::from(state == "Complete"),
                    "startTime": "2026-01-01T00:00:00Z",
                    "completionTime": "2026-01-01T00:00:01Z",
                })
            }
            "Deployment" | "StatefulSet" if self.stalled.contains(&name) => {
                json!({"observedGeneration": generation, "replicas": 1})
            }
            "Deployment" | "StatefulSet" => json!({
                "observedGeneration": generation, "replicas": 1, "readyReplicas": 1,
                "availableReplicas": 1, "updatedReplicas": 1,
                "currentRevision": "r", "updateRevision": "r",
            }),
            "DaemonSet" => json!({
                "observedGeneration": generation, "desiredNumberScheduled": 1,
                "updatedNumberScheduled": 1, "numberReady": 1, "numberAvailable": 1,
            }),
            _ => return,
        };
        if let Some(object) = object.as_object_mut() {
            object.insert("status".to_owned(), status);
        }
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

/// Synthetic API server.
#[derive(Clone)]
pub struct Api(Arc<Shared>);

struct Selection {
    collection: String,
    labels: Vec<(String, String)>,
    name: Option<String>,
}

impl Selection {
    fn admits(&self, path: &str, object: &Value) -> bool {
        path.rsplit_once('/').is_some_and(|(collection, name)| {
            collection == self.collection
                && self.name.as_deref().is_none_or(|wanted| wanted == name)
        }) && self.labels.iter().all(|(key, value)| {
            object
                .pointer("/metadata/labels")
                .and_then(|labels| labels.get(key))
                .and_then(Value::as_str)
                == Some(value)
        })
    }
}

impl Api {
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
        }))
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Verb and path of the writes since the last call.
    pub fn take_writes(&self) -> Vec<String> {
        std::mem::take(&mut self.state().requests)
            .into_iter()
            .filter(|request| !request.starts_with("GET "))
            .collect()
    }

    /// Verb and path of every request since the last call.
    pub fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.state().requests)
    }

    fn answer(&self, request: &ApiRequest<'_>) -> ApiReply {
        let (path, query) = request.path.split_once('?').unwrap_or((request.path, ""));
        let query = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect::<BTreeMap<_, _>>();
        let line = format!("{} {path}", format!("{:?}", request.method).to_uppercase());
        let mut state = self.state();
        if let Some(mut interference) = state.interference.take() {
            interference(&line, &mut state);
            state.interference.get_or_insert(interference);
        }
        state.requests.push(line.clone());
        let body = serde_json::from_slice(request.body).unwrap_or(Value::Null);
        let reply = match request.method {
            ApiMethod::Get if state.unreadable.contains(path) => refusal(500),
            ApiMethod::Get => {
                if let Some(document) = discovery(path) {
                    json_reply(200, &document)
                } else if let Some(object) = state.objects.get(path) {
                    json_reply(200, object)
                } else if is_collection(path) {
                    let selection = selection(path, &query);
                    if query.get("watch").is_some_and(|watch| watch != "false") {
                        drop(state);
                        return self.watch(selection, &query);
                    }
                    let items = state
                        .objects
                        .iter()
                        .filter(|(path, object)| selection.admits(path, object))
                        .map(|(_, object)| object)
                        .collect::<Vec<_>>();
                    json_reply(
                        200,
                        &json!({
                            "apiVersion": "v1", "kind": list_kind(path),
                            "metadata": {"resourceVersion": state.version.to_string()},
                            "items": items,
                        }),
                    )
                } else {
                    refusal(404)
                }
            }
            ApiMethod::Post => {
                let name = body.pointer("/metadata/name").and_then(Value::as_str);
                match name.map(|name| format!("{path}/{name}")) {
                    Some(path) if state.objects.contains_key(&path) => refusal(409),
                    Some(path) => json_reply(201, &state.insert(&path, body)),
                    None => refusal(422),
                }
            }
            ApiMethod::Put | ApiMethod::Patch => {
                change(&mut state, &line, path, request.content_type, body)
            }
            ApiMethod::Delete => {
                let guard = body.get("preconditions").cloned().unwrap_or(Value::Null);
                if let Some(reply) = guarded(&mut state, &line, path, &guard) {
                    reply
                } else {
                    state.remove(path);
                    json_reply(
                        200,
                        &json!({"apiVersion": "v1", "kind": "Status", "metadata": {}, "status": "Success"}),
                    )
                }
            }
        };
        drop(state);
        self.0.changed.notify_all();
        reply
    }

    fn watch(&self, selection: Selection, query: &BTreeMap<String, String>) -> ApiReply {
        let initial = query
            .get("sendInitialEvents")
            .is_some_and(|sent| sent == "true");
        let state = self.state();
        let after = query
            .get("resourceVersion")
            .and_then(|version| version.parse().ok())
            .filter(|version| *version > 0 && !initial);
        let mut pending = Vec::new();
        if after.is_none() {
            for object in state
                .objects
                .iter()
                .filter(|(path, object)| selection.admits(path, object))
                .map(|(_, object)| object)
            {
                pending.extend(event_line("ADDED", object));
            }
        }
        if initial {
            let (version, kind) = served_kind(&selection.collection).unwrap_or_default();
            pending.extend(event_line(
                "BOOKMARK",
                &json!({"apiVersion": version, "kind": kind, "metadata": {
                    "resourceVersion": state.version.to_string(),
                    "annotations": {"k8s.io/initial-events-end": "true"},
                }}),
            ));
        }
        ApiReply {
            status: 200,
            content_type: Some("application/json".to_owned()),
            body: Box::new(Watch {
                shared: self.0.clone(),
                selection,
                after: after.unwrap_or(state.version),
                pending,
                deadline: Instant::now() + WATCH_LIMIT,
            }),
        }
    }
}

impl KubernetesApi for Api {
    fn send(&self, request: ApiRequest<'_>) -> Result<ApiReply, ix_cluster::Error> {
        Ok(self.answer(&request))
    }
}

struct Watch {
    shared: Arc<Shared>,
    selection: Selection,
    after: u64,
    pending: Vec<u8>,
    deadline: Instant,
}

impl Read for Watch {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while self.pending.is_empty() {
            for event in state
                .events
                .iter()
                .filter(|event| event.version > self.after)
            {
                if self.selection.admits(&event.path, &event.object) {
                    self.pending.extend(event_line(event.kind, &event.object));
                }
            }
            self.after = state.version;
            let left = self.deadline.saturating_duration_since(Instant::now());
            if self.pending.is_empty() {
                if left.is_zero() {
                    return Ok(0);
                }
                state = self
                    .shared
                    .changed
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
        let count = self.pending.as_slice().read(buffer)?;
        self.pending.drain(..count);
        Ok(count)
    }
}

fn event_line(kind: &str, object: &Value) -> Vec<u8> {
    format!("{}\n", json!({"type": kind, "object": object})).into_bytes()
}

fn selection(path: &str, query: &BTreeMap<String, String>) -> Selection {
    Selection {
        collection: path.to_owned(),
        labels: query
            .get("labelSelector")
            .into_iter()
            .flat_map(|selector| selector.split(','))
            .filter_map(|term| term.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.trim_start_matches('=').to_owned()))
            .collect(),
        name: query
            .get("fieldSelector")
            .and_then(|field| field.strip_prefix("metadata.name="))
            .map(str::to_owned),
    }
}

fn change(
    state: &mut State,
    line: &str,
    path: &str,
    format: Option<&str>,
    mut body: Value,
) -> ApiReply {
    let guard = body.get("metadata").cloned().unwrap_or(Value::Null);
    if let Some(reply) = guarded(state, line, path, &guard) {
        return reply;
    }
    let Some(mut object) = state.objects.remove(path) else {
        return refusal(404);
    };
    let generation = object
        .pointer("/metadata/generation")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    match format {
        Some("application/json") => {
            for field in ["uid", "creationTimestamp", "namespace"] {
                let value = object.pointer(&format!("/metadata/{field}")).cloned();
                if let (Some(metadata), Some(value)) = (
                    body.get_mut("metadata").and_then(Value::as_object_mut),
                    value,
                ) {
                    metadata.insert(field.to_owned(), value);
                }
            }
            object = body;
        }
        Some("application/strategic-merge-patch+json") => merge(&mut object, &body, true),
        _ => merge(&mut object, &body, false),
    }
    if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.insert("generation".to_owned(), (generation + 1).into());
    }
    state.reconcile(&mut object);
    state.stamp(path, &mut object, "MODIFIED");
    state.objects.insert(path.to_owned(), object.clone());
    json_reply(200, &object)
}

/// Apply a strategic or a JSON merge patch.
fn merge(object: &mut Value, patch: &Value, strategic: bool) {
    let Value::Object(patch) = patch else {
        *object = patch.clone();
        return;
    };
    if !object.is_object() {
        *object = Value::Object(Map::new());
    }
    let Some(fields) = object.as_object_mut() else {
        return;
    };
    for (name, value) in patch.iter().filter(|(name, _)| !name.starts_with('$')) {
        let keys = MERGED
            .iter()
            .find(|(list, _)| strategic && list == name)
            .map(|(_, keys)| *keys);
        match (value, keys) {
            (Value::Null, _) => {
                fields.remove(name);
            }
            (Value::Array(items), Some(keys)) => {
                let list = fields.entry(name.clone()).or_insert_with(|| json!([]));
                let Some(list) = list.as_array_mut() else {
                    continue;
                };
                for item in items {
                    let Some((key, identity)) =
                        keys.iter().find_map(|key| Some((*key, item.get(*key)?)))
                    else {
                        continue;
                    };
                    let position = list
                        .iter()
                        .position(|entry| entry.get(key) == Some(identity));
                    let removed = item.get("$patch").is_some_and(|verb| verb == "delete");
                    match position {
                        Some(position) if removed => {
                            list.remove(position);
                        }
                        Some(position) => {
                            if let Some(entry) = list.get_mut(position) {
                                merge(entry, item, strategic);
                            }
                        }
                        None if removed => {}
                        None => list.push(item.clone()),
                    }
                }
            }
            (Value::Object(_), _) => merge(
                fields.entry(name.clone()).or_insert_with(|| json!({})),
                value,
                strategic,
            ),
            _ => {
                fields.insert(name.clone(), value.clone());
            }
        }
    }
}

/// Refusal of a write to a missing object or under another version.
fn guarded(state: &mut State, line: &str, path: &str, guard: &Value) -> Option<ApiReply> {
    let Some(object) = state.objects.get(path) else {
        return Some(refusal(404));
    };
    let mut complete = true;
    let mut equal = true;
    for field in ["uid", "resourceVersion"] {
        let expected = guard.get(field);
        complete &= expected.is_some();
        equal &= expected
            .is_none_or(|expected| object.pointer(&format!("/metadata/{field}")) == Some(expected));
    }
    if !complete {
        state.unguarded.push(line.to_owned());
    }
    (!equal).then(|| refusal(409))
}

fn json_reply(status: u16, body: &Value) -> ApiReply {
    ApiReply {
        status,
        content_type: Some("application/json".to_owned()),
        body: Box::new(io::Cursor::new(body.to_string().into_bytes())),
    }
}

fn refusal(status: u16) -> ApiReply {
    let reason = match status {
        404 => "NotFound",
        409 => "Conflict",
        _ => "Invalid",
    };
    json_reply(
        status,
        &json!({
            "apiVersion": "v1", "kind": "Status", "metadata": {}, "status": "Failure",
            "message": reason, "reason": reason, "code": status,
        }),
    )
}

fn served() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    KINDS.into_iter().chain(CLUSTER_KINDS).chain(OTHERS)
}

/// Kind of the typed list that a collection returns.
fn list_kind(path: &str) -> String {
    let (_, kind) = served_kind(path).unwrap_or_default();
    format!("{kind}List")
}

fn served_kind(path: &str) -> Option<(&'static str, &'static str)> {
    let plural = path.rsplit('/').next()?;
    served()
        .find(|(_, _, known)| *known == plural)
        .map(|(version, kind, _)| (version, kind))
}

fn is_collection(path: &str) -> bool {
    served().any(|(version, _, plural)| {
        let root = if version == "v1" { "api" } else { "apis" };
        path.starts_with(&format!("/{root}/{version}/")) && path.ends_with(&format!("/{plural}"))
    })
}

fn discovery(path: &str) -> Option<Value> {
    let groups = served()
        .map(|(version, _, _)| version)
        .filter(|version| *version != "v1")
        .collect::<BTreeSet<_>>();
    match path {
        "/version" => Some(json!({
            "major": "1", "minor": "34", "gitVersion": "v1.34.0", "platform": "linux/amd64",
        })),
        "/api" => Some(json!({"kind": "APIVersions", "versions": ["v1"]})),
        "/apis" => Some(json!({
            "apiVersion": "v1", "kind": "APIGroupList",
            "groups": groups.iter().map(|version| {
                let (group, number) = version.split_once('/').unwrap_or_default();
                let entry = json!({"groupVersion": version, "version": number});
                json!({"name": group, "versions": [entry], "preferredVersion": entry})
            }).collect::<Vec<_>>(),
        })),
        "/openapi/v3" => Some(json!({"paths": groups.iter().map(|version| {
            let path = format!("apis/{version}");
            (path.clone(), json!({"serverRelativeURL": format!("/openapi/v3/{path}?hash=0")}))
        }).chain([("api/v1".to_owned(), json!({"serverRelativeURL": "/openapi/v3/api/v1?hash=0"}))])
        .collect::<Map<_, _>>()})),
        path => {
            if let Some(path) = path.strip_prefix("/openapi/v3/") {
                return Some(openapi(path.split_once('/')?.1));
            }
            let version = path
                .strip_prefix("/api/")
                .or_else(|| path.strip_prefix("/apis/"))?;
            let resources = served()
                .filter(|(served, _, _)| *served == version)
                .map(|(_, kind, plural)| {
                    json!({
                        "name": plural, "singularName": kind.to_lowercase(), "kind": kind,
                        "namespaced": !matches!(
                            kind,
                            "Namespace" | "PersistentVolume" | "ClusterRole" | "ClusterRoleBinding"
                        ),
                        "verbs": ["create", "delete", "get", "list", "patch", "update", "watch"],
                    })
                })
                .collect::<Vec<_>>();
            (!resources.is_empty()).then(|| {
                json!({
                    "apiVersion": "v1", "kind": "APIResourceList", "groupVersion": version,
                    "resources": resources,
                })
            })
        }
    }
}

/// Document that offers server-side field validation, as every supported server does.
fn openapi(version: &str) -> Value {
    let (group, number) = version.split_once('/').unwrap_or(("", version));
    let paths = served()
        .filter(|(served, _, _)| *served == version)
        .map(|(_, kind, plural)| {
            let operation = json!({
                "x-kubernetes-group-version-kind": {
                    "group": group, "version": number, "kind": kind,
                },
                "parameters": [{"name": "fieldValidation", "in": "query"}],
                "responses": {},
            });
            (
                format!("/fixture/{version}/{plural}/{{name}}"),
                json!({"patch": operation}),
            )
        })
        .collect::<Map<_, _>>();
    json!({
        "openapi": "3.0.0", "info": {"title": "fixture", "version": "1"},
        "paths": paths, "components": {},
    })
}
