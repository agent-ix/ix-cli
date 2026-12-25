// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Admission of single API requests against the validated effects (FR-160).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::{Mutex, PoisonError};

use ix_cluster::{ApiMethod, ApiReply, ApiRequest, KubernetesApi};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde_json::{Value, json};

use super::http::Request;
use crate::error::conflict;
use crate::patch::{admits_patch, helm_object, same_object};
use crate::plan::Intent;
use crate::revision::{self, Record, Revision};
use crate::{
    ConditionalApi, DeployError, DeployErrorCode, EffectKind, EffectSet, HookDeletion, ObjectKey,
    ObjectVersion, ReleaseKey, RenderScope, WritePrecondition,
};

/// Longest reply that is not a watch, above the size of an `OpenAPI` document.
const MAX_REPLY: u64 = 64 * 1024 * 1024;
/// Seconds after which the API server ends a watch that Helm can open again.
const WATCH_SECONDS: &str = "5";
const STRATEGIC: &str = "application/strategic-merge-patch+json";
/// Read options that select or page objects without widening the admitted name.
const LIST_OPTIONS: [&str; 8] = [
    "limit",
    "continue",
    "resourceVersion",
    "resourceVersionMatch",
    "watch",
    "allowWatchBookmarks",
    "sendInitialEvents",
    "fieldSelector",
];

/// What the command does with the release.
#[derive(Clone, Copy)]
pub(crate) enum Operation {
    /// Install or upgrade to the admitted render.
    Apply {
        /// Intent that the new revision must record.
        intent: Intent,
    },
    /// Remove the recorded objects and every revision.
    Uninstall,
}

/// Validated authority of one Helm command.
pub(crate) struct Admission<'a> {
    /// Release that the command changes.
    pub(crate) release: &'a ReleaseKey,
    /// Objects that the command renders, or that an uninstall removes.
    pub(crate) scope: &'a RenderScope,
    /// Objects of the revision that an upgrade replaces.
    pub(crate) previous: Option<&'a RenderScope>,
    /// Ordered writes with their observed preconditions.
    pub(crate) effects: EffectSet,
    /// Every observed revision.
    pub(crate) revisions: Vec<Revision>,
    /// Effect of the command on the release.
    pub(crate) operation: Operation,
}

/// Evidence about the writes of a finished command.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Verdict {
    /// The endpoint refused a write that was not admitted.
    pub(crate) refused: bool,
    /// The API server refused an admitted write.
    pub(crate) conflicted: bool,
    /// At least one write reached the API server.
    pub(crate) wrote: bool,
}

pub(super) enum Body {
    Whole(Vec<u8>),
    Stream(Box<dyn Read + Send>),
}

/// Reply for the Helm client.
pub(super) struct Answer {
    pub(super) status: u16,
    pub(super) content_type: String,
    pub(super) body: Body,
}

impl Answer {
    pub(super) fn refused(status: u16, message: &str) -> Self {
        let reason = match status {
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "NotFound",
            409 => "Conflict",
            _ => "BadRequest",
        };
        Self {
            status,
            content_type: "application/json".to_owned(),
            body: Body::Whole(
                json!({
                    "apiVersion": "v1", "kind": "Status", "metadata": {},
                    "status": "Failure", "message": message, "reason": reason, "code": status,
                })
                .to_string()
                .into_bytes(),
            ),
        }
    }

    fn absent() -> Self {
        Self::refused(404, "The object was observed absent.")
    }

    fn whole(status: u16, content_type: Option<String>, bytes: Vec<u8>) -> Self {
        Self {
            status,
            content_type: content_type.unwrap_or_else(|| "application/json".to_owned()),
            body: Body::Whole(bytes),
        }
    }
}

struct Tracked {
    version: ObjectVersion,
    record: Record,
}

/// Mutable admission state of one command.
pub(super) struct Policy<'a> {
    api: &'a dyn KubernetesApi,
    release: &'a ReleaseKey,
    scope: &'a RenderScope,
    previous: Option<&'a RenderScope>,
    operation: Operation,
    effects: EffectSet,
    revisions: BTreeMap<String, Tracked>,
    /// Number of the revision that an install or upgrade creates.
    next: u64,
    /// The admitted revision Secret exists, so its objects may follow.
    recorded: bool,
    hooks: BTreeMap<ObjectKey, ObjectVersion>,
    verdict: Verdict,
}

/// Object named by a request path.
enum Target {
    Object(ObjectKey),
    /// A collection, with an object key that carries a placeholder name.
    Collection(ObjectKey),
}

const PLACEHOLDER: &str = "x";

impl Target {
    fn parse(path: &str) -> Option<Self> {
        let mut parts = path.strip_prefix('/')?.split('/');
        let version = match parts.next()? {
            "api" => parts.next()?.to_owned(),
            "apis" => format!("{}/{}", parts.next()?, parts.next()?),
            _ => return None,
        };
        if parts.next()? != "namespaces" {
            return None;
        }
        let namespace = parts.next()?;
        let plural = parts.next()?;
        let name = parts.next();
        if parts.next().is_some() {
            return None;
        }
        let key = ObjectKey::from_plural(&version, plural, namespace, name.unwrap_or(PLACEHOLDER))?;
        Some(if name.is_some() {
            Self::Object(key)
        } else {
            Self::Collection(key)
        })
    }
}

fn is_discovery(path: &str) -> bool {
    let plain = path
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
        && !path.contains("..");
    let parts = path.trim_matches('/').split('/').collect::<Vec<_>>();
    plain
        && match parts.as_slice() {
            ["version" | "api" | "apis"] | ["api", _] | ["apis", _] | ["apis", _, _] => true,
            ["openapi", "v2" | "v3", ..] => true,
            _ => false,
        }
}

/// Answer one authenticated request.
#[implements("FR-160-AC-1")]
pub(super) fn answer(
    policy: &Mutex<Policy<'_>>,
    api: &dyn KubernetesApi,
    request: &Request,
) -> Answer {
    let lock = || policy.lock().unwrap_or_else(PoisonError::into_inner);
    if request.method == ApiMethod::Get {
        // A read holds the policy only for its admission, so a watch blocks no write.
        let path = lock().admit_read(request);
        return match path {
            Some((path, watch)) => read(api, &path, request, watch),
            None => Answer::refused(403, "The read is outside the admitted release."),
        };
    }
    let mut policy = lock();
    match policy.write(request) {
        Ok(answer) => answer,
        Err(message) => {
            policy.verdict.refused = true;
            Answer::refused(403, message)
        }
    }
}

fn read(api: &dyn KubernetesApi, path: &str, request: &Request, watch: bool) -> Answer {
    let accept = request
        .accept
        .as_deref()
        .filter(|_| is_discovery(&request.path));
    let reply = api.send(ApiRequest {
        accept,
        ..ApiRequest::get(path)
    });
    match reply {
        Ok(reply) if watch && reply.status == 200 => Answer {
            status: reply.status,
            content_type: reply
                .content_type
                .unwrap_or_else(|| "application/json".to_owned()),
            body: Body::Stream(reply.body),
        },
        Ok(reply) => match received(reply) {
            Some((status, kind, bytes)) => Answer::whole(status, kind, bytes),
            None => Answer::refused(502, "The Kubernetes reply is incomplete."),
        },
        Err(_) => Answer::refused(502, "The Kubernetes API did not answer."),
    }
}

/// The complete reply, or nothing when it broke off or exceeds the limit.
fn received(reply: ApiReply) -> Option<(u16, Option<String>, Vec<u8>)> {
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

const OUTSIDE: &str = "The write is outside the admitted effects of this release.";
const REVISION: &str = "The revision Secret does not match the admitted release.";

impl<'a> Policy<'a> {
    pub(super) fn new(api: &'a dyn KubernetesApi, admission: Admission<'a>) -> Self {
        let next = admission
            .revisions
            .last()
            .map_or(1, |revision| revision.number.saturating_add(1));
        Self {
            api,
            release: admission.release,
            scope: admission.scope,
            previous: admission.previous,
            operation: admission.operation,
            effects: admission.effects,
            revisions: admission
                .revisions
                .into_iter()
                .map(|revision| {
                    (
                        revision::secret_name(admission.release, revision.number),
                        Tracked {
                            version: revision.version,
                            record: revision.record,
                        },
                    )
                })
                .collect(),
            next,
            recorded: false,
            hooks: BTreeMap::new(),
            verdict: Verdict::default(),
        }
    }

    pub(super) const fn verdict(&self) -> Verdict {
        self.verdict
    }

    fn is_revision(&self, key: &ObjectKey) -> bool {
        key.kind() == "Secret"
            && key.namespace() == self.release.namespace()
            && (self.revisions.contains_key(key.name())
                || key.name() == revision::secret_name(self.release, self.next))
    }

    fn is_known(&self, key: &ObjectKey) -> bool {
        self.scope.contains(key) || self.previous.is_some_and(|scope| scope.contains(key))
    }

    /// Path to forward for an admitted read, and whether it is a watch.
    fn admit_read(&self, request: &Request) -> Option<(String, bool)> {
        if is_discovery(&request.path) {
            return Some((request.path.clone(), false));
        }
        let option = |name: &str| {
            request
                .query
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        match Target::parse(&request.path)? {
            Target::Object(key) => {
                (self.is_known(&key) || self.is_revision(&key)).then(|| (key.path(), false))
            }
            Target::Collection(key) => {
                let mut query = form_urlencoded::Serializer::new(String::new());
                if let Some(selector) = option("labelSelector") {
                    // Helm's own terms may narrow this selector, never widen it.
                    let terms = selector.split(',').collect::<BTreeSet<_>>();
                    let name = format!("name={}", self.release.name().as_str());
                    if key.kind() != "Secret"
                        || key.namespace() != self.release.namespace()
                        || !terms.contains("owner=helm")
                        || !terms.contains(name.as_str())
                        || option("watch").is_some()
                    {
                        return None;
                    }
                    query.append_pair("labelSelector", selector);
                } else {
                    let name = option("fieldSelector")?.strip_prefix("metadata.name=")?;
                    let object = key.named(name)?;
                    if !self.is_known(&object) {
                        return None;
                    }
                }
                let watch = matches!(option("watch"), Some("true" | "1"));
                for (name, value) in &request.query {
                    if LIST_OPTIONS.contains(&name.as_str()) {
                        query.append_pair(name, value);
                    }
                }
                if watch {
                    query.append_pair("timeoutSeconds", WATCH_SECONDS);
                }
                Some((format!("{}?{}", key.collection(), query.finish()), watch))
            }
        }
    }

    fn write(&mut self, request: &Request) -> Result<Answer, &'static str> {
        if request.query.iter().any(|(name, _)| name == "dryRun") {
            return Err(OUTSIDE);
        }
        let body = if request.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&request.body).map_err(|_| OUTSIDE)?
        };
        let target = Target::parse(&request.path).ok_or(OUTSIDE)?;
        match (request.method, target) {
            (ApiMethod::Post, Target::Collection(key)) => {
                let name = body
                    .pointer("/metadata/name")
                    .and_then(Value::as_str)
                    .ok_or(OUTSIDE)?;
                let key = key.named(name).ok_or(OUTSIDE)?;
                if self.is_revision(&key) {
                    self.record(&key, body)
                } else {
                    self.create(&key, &body)
                }
            }
            (ApiMethod::Put, Target::Object(key)) if self.is_revision(&key) => {
                self.replace_revision(&key, body)
            }
            (ApiMethod::Patch, Target::Object(key))
                if request.content_type.as_deref() == Some(STRATEGIC) =>
            {
                self.patch(&key, &body)
            }
            (ApiMethod::Delete, Target::Object(key)) if self.is_revision(&key) => {
                self.delete_revision(&key)
            }
            (ApiMethod::Delete, Target::Object(key)) => self.delete(&key, &body),
            _ => Err(OUTSIDE),
        }
    }

    /// Forward one admitted write and keep the reply for Helm.
    fn forward(&mut self, method: ApiMethod, path: &str, kind: &str, body: &Value) -> Forwarded {
        let bytes = body.to_string().into_bytes();
        self.verdict.wrote = true;
        let reply = self
            .api
            .send(ApiRequest {
                method,
                path,
                accept: None,
                content_type: Some(kind),
                body: &bytes,
            })
            .ok()
            .and_then(received);
        let Some((status, kind, bytes)) = reply else {
            self.verdict.conflicted = true;
            return Forwarded {
                answer: Answer::refused(502, "The Kubernetes API did not confirm the write."),
                object: None,
            };
        };
        let accepted = (200..300).contains(&status);
        self.verdict.conflicted |= !accepted;
        Forwarded {
            object: accepted.then(|| serde_json::from_slice(&bytes).unwrap_or(Value::Null)),
            answer: Answer::whole(status, kind, bytes),
        }
    }

    #[implements("FR-160-AC-5")]
    fn record(&mut self, key: &ObjectKey, body: Value) -> Result<Answer, &'static str> {
        let Operation::Apply { intent } = self.operation else {
            return Err(REVISION);
        };
        let proposed = revision::proposed(self.release, &body).ok_or(REVISION)?;
        if self.recorded
            || proposed.number != self.next
            || proposed.intent != Some(intent)
            || !self.scope.matches_documents(&proposed.record.documents())
        {
            return Err(REVISION);
        }
        let forwarded = self.forward(
            ApiMethod::Post,
            &key.collection(),
            "application/json",
            &body,
        );
        if let Some(version) = forwarded.version() {
            self.recorded = true;
            self.revisions.insert(
                key.name().to_owned(),
                Tracked {
                    version,
                    record: proposed.record,
                },
            );
        }
        Ok(forwarded.answer)
    }

    #[implements("FR-160-AC-5")]
    fn replace_revision(&mut self, key: &ObjectKey, body: Value) -> Result<Answer, &'static str> {
        let proposed = revision::proposed(self.release, &body).ok_or(REVISION)?;
        let tracked = self.revisions.get(key.name()).ok_or(REVISION)?;
        if proposed.record != tracked.record {
            return Err(REVISION);
        }
        let body = with_version(body, &tracked.version).ok_or(REVISION)?;
        let forwarded = self.forward(ApiMethod::Put, &key.path(), "application/json", &body);
        if let Some(version) = forwarded.version()
            && let Some(tracked) = self.revisions.get_mut(key.name())
        {
            tracked.version = version;
        }
        Ok(forwarded.answer)
    }

    fn delete_revision(&mut self, key: &ObjectKey) -> Result<Answer, &'static str> {
        let current = revision::secret_name(self.release, self.next);
        let Some(tracked) = self.revisions.get(key.name()) else {
            return Ok(Answer::absent());
        };
        if key.name() == current && matches!(self.operation, Operation::Apply { .. }) {
            return Err(REVISION);
        }
        let options = delete_options(&Value::Null, &tracked.version);
        let forwarded = self.forward(ApiMethod::Delete, &key.path(), "application/json", &options);
        if forwarded.object.is_some() {
            self.revisions.remove(key.name());
        }
        Ok(forwarded.answer)
    }

    fn create(&mut self, key: &ObjectKey, body: &Value) -> Result<Answer, &'static str> {
        if matches!(self.operation, Operation::Apply { .. }) && !self.recorded {
            return Err(REVISION);
        }
        let rendered = self.scope.body(key).ok_or(OUTSIDE)?;
        let hook = self.scope.hook(key).is_some();
        let expected = if hook {
            rendered.clone()
        } else {
            helm_object(rendered, self.release)
        };
        if !same_object(body, &expected) {
            return Err(OUTSIDE);
        }
        let forwarded = self.dispatch(key, EffectKind::Create, body)?;
        if hook && let Some(version) = forwarded.version() {
            self.hooks.insert(key.clone(), version);
        }
        Ok(forwarded.answer)
    }

    #[implements("FR-160-AC-3")]
    fn patch(&mut self, key: &ObjectKey, body: &Value) -> Result<Answer, &'static str> {
        let rendered = self.scope.body(key).ok_or(OUTSIDE)?;
        if !self.recorded || !admits_patch(body, &helm_object(rendered, self.release)) {
            return Err(OUTSIDE);
        }
        Ok(self.dispatch(key, EffectKind::Update, body)?.answer)
    }

    #[implements("FR-160-AC-6")]
    fn delete(&mut self, key: &ObjectKey, body: &Value) -> Result<Answer, &'static str> {
        for kind in [EffectKind::Prune, EffectKind::DeleteFailedHook] {
            if self.effects.precondition(key, kind).is_some() {
                return Ok(self.dispatch(key, kind, body)?.answer);
            }
        }
        if let Some(created) = self.hooks.get(key).cloned() {
            return self.delete_hook(key, &created, body);
        }
        // An uninstall names every recorded object. Its admission left out the objects
        // that were absent and those of another owner.
        let absent = match self.operation {
            Operation::Uninstall => self.is_known(key),
            Operation::Apply { .. } => {
                self.scope.hook(key).is_some()
                    && self.effects.precondition(key, EffectKind::Create)
                        == Some(&WritePrecondition::Absent)
            }
        };
        if absent {
            Ok(Answer::absent())
        } else {
            Err(OUTSIDE)
        }
    }

    /// Delete a hook of this command after reading its terminal state.
    fn delete_hook(
        &mut self,
        key: &ObjectKey,
        created: &ObjectVersion,
        body: &Value,
    ) -> Result<Answer, &'static str> {
        const LIVE: &str = "The hook has no state that admits its deletion.";
        let policy = self.scope.hook(key).ok_or(OUTSIDE)?;
        let path = key.path();
        let live = self
            .api
            .send(ApiRequest::get(&path))
            .ok()
            .and_then(received)
            .ok_or(LIVE)?;
        if live.0 == 404 {
            return Ok(Answer::absent());
        }
        let live: Value = serde_json::from_slice(&live.2).map_err(|_| LIVE)?;
        let version = object_version(&live).ok_or(LIVE)?;
        let terminal = if key.kind() == "Job" {
            let done = |state| job_state(&live, state);
            done("Complete") && policy.contains(&HookDeletion::Succeeded)
                || done("Failed") && policy.contains(&HookDeletion::Failed)
        } else {
            policy.contains(&HookDeletion::Succeeded) || policy.contains(&HookDeletion::Failed)
        };
        if version.uid() != created.uid() || !terminal {
            return Err(LIVE);
        }
        let options = delete_options(body, &version);
        let forwarded = self.forward(ApiMethod::Delete, &path, "application/json", &options);
        if forwarded.object.is_some() {
            self.hooks.remove(key);
        }
        Ok(forwarded.answer)
    }

    /// Send one write through the admitted effect of its object.
    #[implements("FR-160-AC-2", "FR-160-AC-4")]
    fn dispatch(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        body: &Value,
    ) -> Result<Forwarded, &'static str> {
        let rendered = match kind {
            EffectKind::Create | EffectKind::Update => self
                .scope
                .body(key)
                .map(|rendered| rendered.to_string().into_bytes()),
            EffectKind::Prune | EffectKind::DeleteFailedHook => None,
        };
        let mut effects = std::mem::take(&mut self.effects);
        let mut conditional = Conditional {
            policy: self,
            body,
            forwarded: None,
        };
        // The effect set decides over the rendered payload. The request that Helm made
        // for it is what the API server receives.
        let result = effects.dispatch(&mut conditional, key, kind, rendered.as_deref());
        let forwarded = conditional.forwarded;
        self.effects = effects;
        match (forwarded, result) {
            (Some(forwarded), _) => Ok(forwarded),
            (None, _) => Err(OUTSIDE),
        }
    }
}

/// Reply to one forwarded write, with the accepted object.
struct Forwarded {
    answer: Answer,
    object: Option<Value>,
}

impl Forwarded {
    fn version(&self) -> Option<ObjectVersion> {
        object_version(self.object.as_ref()?)
    }
}

/// Adds the admitted precondition to the request that Helm made.
struct Conditional<'p, 'a, 'b> {
    policy: &'p mut Policy<'a>,
    body: &'b Value,
    forwarded: Option<Forwarded>,
}

impl ConditionalApi for Conditional<'_, '_, '_> {
    fn write(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
        _body: Option<&[u8]>,
    ) -> Result<(), DeployError> {
        let outside = || conflict(OUTSIDE);
        let (method, path, format, body) = match (kind, expected) {
            (EffectKind::Create, WritePrecondition::Absent) => (
                ApiMethod::Post,
                key.collection(),
                "application/json",
                self.body.clone(),
            ),
            (EffectKind::Update, WritePrecondition::Exact(version)) => (
                ApiMethod::Patch,
                key.path(),
                STRATEGIC,
                with_version(self.body.clone(), version).ok_or_else(outside)?,
            ),
            (
                EffectKind::Prune | EffectKind::DeleteFailedHook,
                WritePrecondition::Exact(version),
            ) => (
                ApiMethod::Delete,
                key.path(),
                "application/json",
                delete_options(self.body, version),
            ),
            _ => return Err(outside()),
        };
        let forwarded = self.policy.forward(method, &path, format, &body);
        let accepted = forwarded.object.is_some();
        self.forwarded = Some(forwarded);
        if accepted {
            Ok(())
        } else {
            Err(DeployError::new(
                DeployErrorCode::Conflict,
                "The API server refused the admitted write.",
            ))
        }
    }

    fn write_secret(
        &mut self,
        _key: &ObjectKey,
        _kind: EffectKind,
        _expected: &WritePrecondition,
        _values: &BTreeMap<String, SecretValue>,
    ) -> Result<(), DeployError> {
        Err(conflict(OUTSIDE))
    }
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
