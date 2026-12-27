// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Admission of single API requests against the validated effects (FR-160).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::{Mutex, PoisonError};

use ix_cluster::{ApiMethod, ApiRequest, KubernetesApi};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde_json::{Value, json};

use super::narrow;
use super::protobuf::{self, PROTOBUF};
use super::{RequestApi, http::Request};
use crate::error::conflict;
use crate::kube::{
    Kube, STATUS_ATTEMPTS, delete_options, job_state, object_version, received, with_version,
};
use crate::patch::{admits_patch, helm_object, same_object};
use crate::plan::Intent;
use crate::revision::{self, Record, Revision};
use crate::{
    ConditionalApi, DeployError, DeployErrorCode, EffectKind, EffectSet, HookDeletion, ObjectKey,
    ObjectVersion, ReleaseKey, RenderScope, WritePrecondition,
};

/// Seconds after which the API server ends a watch that Helm can open again.
const WATCH_SECONDS: &str = "5";
const STRATEGIC: &str = "application/strategic-merge-patch+json";
const APPLY: &str = "application/apply-patch+yaml";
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
    /// Observed content of the objects that exist, as `kube::content` returns it.
    pub(crate) contents: BTreeMap<ObjectKey, Value>,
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
    api: RequestApi<'a>,
    release: &'a ReleaseKey,
    scope: &'a RenderScope,
    previous: Option<&'a RenderScope>,
    operation: Operation,
    effects: EffectSet,
    contents: BTreeMap<ObjectKey, Value>,
    revisions: BTreeMap<String, Tracked>,
    /// Number of the revision that an install or upgrade creates.
    next: u64,
    /// The admitted revision Secret exists, so its objects may follow.
    recorded: bool,
    hooks: BTreeMap<ObjectKey, ObjectVersion>,
    verdict: Verdict,
}

/// Read that the endpoint forwards.
struct AdmittedRead {
    path: String,
    watch: bool,
    /// Objects to keep in the reply, when the path covers a whole collection.
    names: Option<BTreeSet<String>>,
}

impl AdmittedRead {
    const fn one(path: String) -> Self {
        Self {
            path,
            watch: false,
            names: None,
        }
    }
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
        let (namespace, plural) = match parts.next()? {
            "namespaces" => (Some(parts.next()?), parts.next()?),
            plural => (None, plural),
        };
        let name = parts.next();
        if parts.next().is_some() {
            return None;
        }
        let object = name.unwrap_or(PLACEHOLDER);
        let key = match namespace {
            Some(namespace) => ObjectKey::from_plural(&version, plural, namespace, object),
            None => ObjectKey::from_cluster_plural(&version, plural, object),
        }?;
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
        && matches!(
            parts.as_slice(),
            ["version" | "api" | "apis"]
                | ["api" | "apis", _]
                | ["apis", _, _]
                | ["openapi", "v2" | "v3", ..]
        )
}

/// Answer one authenticated request.
#[implements("FR-160-AC-1")]
pub(super) fn answer<'a>(
    policy: &Mutex<Policy<'a>>,
    api: RequestApi<'a>,
    request: &Request,
) -> Answer {
    let lock = || policy.lock().unwrap_or_else(PoisonError::into_inner);
    if request.method == ApiMethod::Get {
        // A read holds the policy only for its admission, so a watch blocks no write.
        let path = lock().admit_read(request);
        return match path {
            Some(admitted) => read(&api, admitted, request),
            None => Answer::refused(403, "The read is outside the admitted release."),
        };
    }
    let mut policy = lock();
    policy.api = api;
    match policy.write(request) {
        Ok(answer) => answer,
        Err(message) => {
            policy.verdict.refused = true;
            Answer::refused(403, message)
        }
    }
}

fn read(api: &dyn KubernetesApi, admitted: AdmittedRead, request: &Request) -> Answer {
    let accept = request
        .accept
        .as_deref()
        .filter(|_| is_discovery(&request.path));
    let reply = api.send(ApiRequest {
        accept,
        ..ApiRequest::get(&admitted.path)
    });
    match reply {
        Ok(reply) if admitted.watch && reply.status == 200 => Answer {
            status: reply.status,
            content_type: reply
                .content_type
                .unwrap_or_else(|| "application/json".to_owned()),
            body: Body::Stream(match admitted.names {
                Some(names) => Box::new(narrow::Events::new(reply.body, names)),
                None => reply.body,
            }),
        },
        Ok(reply) => match received(reply).and_then(|(status, kind, bytes)| {
            let bytes = match &admitted.names {
                Some(names) if status == 200 => narrow::list(&bytes, names)?,
                _ => bytes,
            };
            Some((status, kind, bytes))
        }) {
            Some((status, kind, bytes)) => Answer::whole(status, kind, bytes),
            None => Answer::refused(502, "The Kubernetes reply is incomplete."),
        },
        Err(_) => Answer::refused(502, "The Kubernetes API did not answer."),
    }
}

const OUTSIDE: &str = "The write is outside the admitted effects of this release.";
const REVISION: &str = "The revision Secret does not match the admitted release.";

impl<'a> Policy<'a> {
    pub(super) fn new(api: RequestApi<'a>, admission: Admission<'a>) -> Self {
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
            contents: admission.contents,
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

    /// Present version of an object of which only the status changed since its observation.
    fn unchanged(&self, key: &ObjectKey) -> Option<ObjectVersion> {
        Kube::new(&self.api).unchanged(&key.path(), self.contents.get(key)?)
    }

    fn is_revision(&self, key: &ObjectKey) -> bool {
        key.kind() == "Secret"
            && key.namespace() == Some(self.release.namespace())
            && (self.revisions.contains_key(key.name())
                || key.name() == revision::secret_name(self.release, self.next))
    }

    fn is_known(&self, key: &ObjectKey) -> bool {
        self.scope.contains(key) || self.previous.is_some_and(|scope| scope.contains(key))
    }

    /// Names of the release objects in one collection.
    fn known_names(&self, collection: &ObjectKey) -> BTreeSet<String> {
        self.scope
            .objects()
            .chain(self.previous.into_iter().flat_map(RenderScope::objects))
            .filter(|key| key.collection() == collection.collection())
            .map(|key| key.name().to_owned())
            .collect()
    }

    /// Decide one read. A selector may narrow it, never widen it.
    #[implements("FR-160-AC-1", "FR-160-AC-8")]
    fn admit_read(&self, request: &Request) -> Option<AdmittedRead> {
        if is_discovery(&request.path) {
            return Some(AdmittedRead::one(request.path.clone()));
        }
        let option = |name: &str| {
            request
                .query
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        match Target::parse(&request.path)? {
            Target::Object(key) => (self.is_known(&key) || self.is_revision(&key))
                .then(|| AdmittedRead::one(key.path())),
            Target::Collection(key) => {
                let mut names = None;
                let mut query = form_urlencoded::Serializer::new(String::new());
                if let Some(selector) = option("labelSelector") {
                    // Helm's own terms may narrow this selector, never widen it.
                    let terms = selector.split(',').collect::<BTreeSet<_>>();
                    let name = format!("name={}", self.release.name().as_str());
                    if key.kind() != "Secret"
                        || key.namespace() != Some(self.release.namespace())
                        || !terms.contains("owner=helm")
                        || !terms.contains(name.as_str())
                        || option("watch").is_some()
                    {
                        return None;
                    }
                    query.append_pair("labelSelector", selector);
                } else if let Some(selector) = option("fieldSelector") {
                    let name = selector.strip_prefix("metadata.name=")?;
                    let object = key.named(name)?;
                    if !self.is_known(&object) {
                        return None;
                    }
                } else {
                    // Helm 4 waits for hooks over their whole namespace.
                    let known = self.known_names(&key);
                    if known.is_empty() {
                        return None;
                    }
                    names = Some(known);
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
                Some(AdmittedRead {
                    path: format!("{}?{}", key.collection(), query.finish()),
                    watch,
                    names,
                })
            }
        }
    }

    fn write(&mut self, request: &Request) -> Result<Answer, &'static str> {
        if request.query.iter().any(|(name, _)| name == "dryRun") {
            return Err(OUTSIDE);
        }
        let body = if request.body.is_empty() {
            Value::Null
        } else if request.content_type.as_deref() == Some(PROTOBUF) {
            protobuf::decode(&request.body).ok_or(OUTSIDE)?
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
                    self.record(&key, &body)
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
            // Helm 4 uninstalls with server-side apply for its hooks and has no option for it.
            // A create is the only admitted write of a complete hook.
            (ApiMethod::Patch, Target::Object(key))
                if matches!(self.operation, Operation::Uninstall)
                    && request.content_type.as_deref() == Some(APPLY) =>
            {
                self.create(&key, &body)
            }
            (ApiMethod::Delete, Target::Object(key)) if self.is_revision(&key) => {
                self.delete_revision(&key)
            }
            (ApiMethod::Delete, Target::Object(key)) => self.delete(&key, &body),
            _ => Err(OUTSIDE),
        }
    }

    /// Forward one admitted write and record a refusal of the API server.
    fn forward(&mut self, method: ApiMethod, path: &str, kind: &str, body: &Value) -> Forwarded {
        let forwarded = self.send(method, path, kind, body);
        self.verdict.conflicted |= forwarded.object.is_none();
        forwarded
    }

    /// Send one admitted write and keep the reply for Helm.
    fn send(&mut self, method: ApiMethod, path: &str, kind: &str, body: &Value) -> Forwarded {
        let bytes = body.to_string().into_bytes();
        self.verdict.wrote = true;
        let reply = self
            .api
            .send(ApiRequest {
                method,
                path: &managed(method, path),
                accept: None,
                content_type: Some(kind),
                body: &bytes,
            })
            .ok()
            .and_then(received);
        let Some((status, kind, bytes)) = reply else {
            return Forwarded {
                answer: Answer::refused(502, "The Kubernetes API did not confirm the write."),
                object: None,
            };
        };
        let accepted = (200..300).contains(&status);
        Forwarded {
            object: accepted.then(|| serde_json::from_slice(&bytes).unwrap_or(Value::Null)),
            answer: Answer::whole(status, kind, bytes),
        }
    }

    #[implements("FR-160-AC-5")]
    fn record(&mut self, key: &ObjectKey, body: &Value) -> Result<Answer, &'static str> {
        let Operation::Apply { intent } = self.operation else {
            return Err(REVISION);
        };
        let proposed = revision::proposed(self.release, body).ok_or(REVISION)?;
        if self.recorded
            || proposed.number != self.next
            || proposed.intent != Some(intent)
            || !self.scope.matches_documents(&proposed.record.documents())
        {
            return Err(REVISION);
        }
        let forwarded = self.forward(ApiMethod::Post, &key.collection(), "application/json", body);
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

/// Name Helm as the field manager, as its own requests do.
fn managed(method: ApiMethod, path: &str) -> String {
    match method {
        ApiMethod::Get | ApiMethod::Delete => path.to_owned(),
        ApiMethod::Post | ApiMethod::Put | ApiMethod::Patch => {
            format!("{path}?fieldManager=helm")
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

impl Conditional<'_, '_, '_> {
    /// Send the request of Helm once under one precondition.
    fn send(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
    ) -> Result<Forwarded, DeployError> {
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
        Ok(self.policy.send(method, &path, format, &body))
    }
}

impl ConditionalApi for Conditional<'_, '_, '_> {
    #[implements("FR-160-AC-4")]
    fn write(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
        _body: Option<&[u8]>,
    ) -> Result<(), DeployError> {
        let mut forwarded = self.send(key, kind, expected)?;
        // A failed hook is admitted by its status, so a changed status ends its cleanup.
        if matches!(kind, EffectKind::Update | EffectKind::Prune) {
            for _ in 0..STATUS_ATTEMPTS {
                if forwarded.answer.status != 409 {
                    break;
                }
                let Some(version) = self.policy.unchanged(key) else {
                    break;
                };
                forwarded = self.send(key, kind, &WritePrecondition::Exact(version))?;
            }
        }
        self.policy.verdict.conflicted |= forwarded.object.is_none();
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
