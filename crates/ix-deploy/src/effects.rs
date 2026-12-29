// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Explicit resource admission and guarded write evidence (FR-112 and FR-113).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use ix_discovery::Namespace;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::Serialize;

use crate::error::{conflict, invalid};
use crate::{Content, DeployError, ReleaseKey};

/// Name prefix of the Secrets in which Helm records release revisions.
pub(crate) const HELM_STORAGE: &str = "sh.helm.release.v1.";

/// API version, kind and plural of each namespaced object that a render can hold.
///
/// A `Role` or `RoleBinding` also needs an exact access profile from `crate::grant`.
pub(crate) const KINDS: [(&str, &str, &str); 16] = [
    ("v1", "ConfigMap", "configmaps"),
    ("v1", "Secret", "secrets"),
    ("v1", "Service", "services"),
    ("v1", "ServiceAccount", "serviceaccounts"),
    ("v1", "PersistentVolumeClaim", "persistentvolumeclaims"),
    ("apps/v1", "Deployment", "deployments"),
    ("apps/v1", "DaemonSet", "daemonsets"),
    ("apps/v1", "StatefulSet", "statefulsets"),
    ("batch/v1", "Job", "jobs"),
    ("batch/v1", "CronJob", "cronjobs"),
    ("networking.k8s.io/v1", "Ingress", "ingresses"),
    ("networking.k8s.io/v1", "NetworkPolicy", "networkpolicies"),
    ("policy/v1", "PodDisruptionBudget", "poddisruptionbudgets"),
    (
        "autoscaling/v2",
        "HorizontalPodAutoscaler",
        "horizontalpodautoscalers",
    ),
    ("rbac.authorization.k8s.io/v1", "Role", "roles"),
    (
        "rbac.authorization.k8s.io/v1",
        "RoleBinding",
        "rolebindings",
    ),
];

/// Cluster-scoped kinds. Each object needs a capability of `crate::grant`.
pub(crate) const CLUSTER_KINDS: [(&str, &str, &str); 3] = [
    ("v1", "PersistentVolume", "persistentvolumes"),
    (
        "rbac.authorization.k8s.io/v1",
        "ClusterRole",
        "clusterroles",
    ),
    (
        "rbac.authorization.k8s.io/v1",
        "ClusterRoleBinding",
        "clusterrolebindings",
    ),
];

/// Exact API object exposed by deployment rendering.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ObjectKey {
    api_version: String,
    kind: String,
    /// Absent for a cluster-scoped object.
    #[serde(skip_serializing_if = "Option::is_none")]
    namespace: Option<Namespace>,
    name: String,
}

impl ObjectKey {
    /// Validate a name in the supported, namespaced API surface.
    ///
    /// # Errors
    /// Returns a refusal for an unclassified API kind or invalid object name.
    pub fn try_new(
        api_version: &str,
        kind: &str,
        namespace: Namespace,
        name: &str,
    ) -> Result<Self, DeployError> {
        let supported = KINDS
            .iter()
            .any(|(version, served, _)| *version == api_version && *served == kind);
        if !supported || !dns_subdomain(name) {
            return Err(unclassified());
        }
        Ok(Self {
            api_version: api_version.to_owned(),
            kind: kind.to_owned(),
            namespace: Some(namespace),
            name: name.to_owned(),
        })
    }

    /// Bind a name to a cluster-scoped kind. Only a capability admits the object.
    pub(crate) fn cluster_scoped(api_version: &str, kind: &str, name: &str) -> Option<Self> {
        let supported = CLUSTER_KINDS
            .iter()
            .any(|(version, served, _)| *version == api_version && *served == kind);
        (supported && dns_subdomain(name)).then(|| Self {
            api_version: api_version.to_owned(),
            kind: kind.to_owned(),
            namespace: None,
            name: name.to_owned(),
        })
    }

    /// Whether this object grants Kubernetes rights.
    pub(crate) fn is_access(&self) -> bool {
        self.api_version.starts_with("rbac.authorization.k8s.io/")
    }

    pub(crate) fn api_version(&self) -> &str {
        &self.api_version
    }

    /// API name of the object.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Namespace of this object, or `None` for a cluster-scoped object.
    #[must_use]
    pub const fn namespace(&self) -> Option<&Namespace> {
        self.namespace.as_ref()
    }

    /// Name for a message, after the namespace of a namespaced object.
    #[must_use]
    pub fn qualified_name(&self) -> String {
        self.namespace.as_ref().map_or_else(
            || self.name.clone(),
            |namespace| format!("{namespace}/{}", self.name),
        )
    }

    /// Kind from the admitted API group.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// Collection path of this kind in its scope of the Kubernetes API.
    pub(crate) fn collection(&self) -> String {
        let root = if self.api_version == "v1" {
            "api"
        } else {
            "apis"
        };
        let plural = KINDS
            .iter()
            .chain(&CLUSTER_KINDS)
            .find(|(_, kind, _)| *kind == self.kind)
            .map_or("", |(_, _, plural)| *plural);
        let version = &self.api_version;
        self.namespace.as_ref().map_or_else(
            || format!("/{root}/{version}/{plural}"),
            |namespace| format!("/{root}/{version}/namespaces/{namespace}/{plural}"),
        )
    }

    /// The object of the same kind and scope with another name.
    pub(crate) fn named(&self, name: &str) -> Option<Self> {
        dns_subdomain(name).then(|| Self {
            name: name.to_owned(),
            ..self.clone()
        })
    }

    /// Path of this object in the Kubernetes API.
    pub(crate) fn path(&self) -> String {
        format!("{}/{}", self.collection(), self.name)
    }

    /// Bind a name to the kind that an API group serves under one plural.
    pub(crate) fn from_plural(
        api_version: &str,
        plural: &str,
        namespace: &str,
        name: &str,
    ) -> Option<Self> {
        let (_, kind, _) = KINDS
            .iter()
            .find(|(version, _, served)| *version == api_version && *served == plural)?;
        Self::try_new(api_version, kind, Namespace::try_new(namespace).ok()?, name).ok()
    }

    /// Bind a name to the cluster-scoped kind that an API group serves under one plural.
    pub(crate) fn from_cluster_plural(api_version: &str, plural: &str, name: &str) -> Option<Self> {
        let (_, kind, _) = CLUSTER_KINDS
            .iter()
            .find(|(version, _, served)| *version == api_version && *served == plural)?;
        Self::cluster_scoped(api_version, kind, name)
    }
}

pub(crate) fn unclassified() -> DeployError {
    invalid("Chart requests a resource outside the admitted namespaced API.")
}

fn dns_subdomain(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value
            .split('.')
            .all(|label| Namespace::try_new(label).is_ok())
}

/// Kubernetes identity and resource version from one observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjectVersion {
    uid: String,
    resource_version: String,
}

impl ObjectVersion {
    /// Record both server-provided version coordinates.
    ///
    /// # Errors
    /// An empty identity or revision is indeterminate.
    pub fn try_new(uid: String, resource_version: String) -> Result<Self, DeployError> {
        if uid.is_empty() || resource_version.is_empty() {
            return Err(invalid(
                "Live object identity and resource version are required.",
            ));
        }
        Ok(Self {
            uid,
            resource_version,
        })
    }

    /// Server-assigned object UID.
    #[must_use]
    pub fn uid(&self) -> &str {
        &self.uid
    }

    /// Observed server resource version.
    #[must_use]
    pub fn resource_version(&self) -> &str {
        &self.resource_version
    }
}

/// Conditional-write evidence passed to the guarded provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WritePrecondition {
    /// Use create semantics which fail if another writer owns the name.
    Absent,
    /// Use server-enforced UID and resource version guards.
    Exact(ObjectVersion),
}

/// Explicit and implicit Helm or credential write operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectKind {
    /// Create a new object.
    Create,
    /// Change an existing object.
    Update,
    /// Remove an old revision's object.
    Prune,
    /// Delete a previously failed hook owned by the same release.
    DeleteFailedHook,
}

/// A verified object owner for an admissible effect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EffectOwner {
    /// A specific release owns its objects.
    Release(ReleaseKey),
    /// The registry credential provider owns the shared pull Secret.
    Registry,
}

/// Input to whole-plan effect admission.
pub struct Effect {
    /// API object receiving the effect.
    pub key: ObjectKey,
    /// Type of write requiring authorization.
    pub kind: EffectKind,
    /// Admitted owner for the proposed write.
    pub owner: EffectOwner,
    /// Confirmed live owner, absent when the object was observed absent.
    pub live_owner: Option<EffectOwner>,
    /// Object evidence observed under the bound cluster lease.
    pub precondition: WritePrecondition,
    /// Whether a preexisting hook was observed failed.
    pub failed_hook: bool,
    /// Rendered payload of a create or update.
    pub content: Option<Content>,
}

/// Read result for an object in a chart's complete Helm write set.
#[derive(Clone)]
pub enum ObjectObservation {
    /// The provider confirmed absence for this exact qualified object.
    Absent,
    /// Current object identity, ownership and hook condition.
    Present {
        /// Verified owner, when the object can be associated with an admitted controller.
        owner: Option<EffectOwner>,
        /// Current UID and resource version.
        version: ObjectVersion,
        /// Whether an existing hook Job is terminally failed.
        failed_hook: bool,
    },
}

/// Derive normal writes, default hook deletion and revision pruning from observed renders.
///
/// # Errors
/// Refuses missing live evidence, foreign ownership, or unsafe cleanup.
#[implements("FR-112-AC-3", "FR-112-AC-4")]
pub fn plan_helm_effects(
    release: &ReleaseKey,
    desired: &crate::RenderScope,
    previous: Option<&crate::RenderScope>,
    observed: &BTreeMap<ObjectKey, ObjectObservation>,
) -> Result<EffectSet, DeployError> {
    let owner = EffectOwner::Release(release.clone());
    let current = |key: &ObjectKey| observation(observed, key);
    let create = |key: &ObjectKey| Effect {
        key: key.clone(),
        kind: EffectKind::Create,
        owner: owner.clone(),
        live_owner: None,
        precondition: WritePrecondition::Absent,
        failed_hook: false,
        content: desired.content(key),
    };
    let mut effects = Vec::new();
    for key in desired.objects() {
        match current(key)? {
            ObjectObservation::Absent => effects.push(create(key)),
            ObjectObservation::Present {
                owner: live_owner,
                version,
                failed_hook,
            } => {
                let hook = desired.hook(key);
                if hook.is_some_and(|policy| !policy.contains(&crate::HookDeletion::BeforeCreation))
                {
                    return Err(conflict(
                        "The selected Helm hook cannot replace its existing object.",
                    ));
                }
                let hook = hook.is_some();
                effects.push(Effect {
                    key: key.clone(),
                    kind: if hook {
                        EffectKind::DeleteFailedHook
                    } else {
                        EffectKind::Update
                    },
                    owner: owner.clone(),
                    live_owner: live_owner.clone(),
                    precondition: WritePrecondition::Exact(version.clone()),
                    failed_hook: *failed_hook,
                    content: if hook { None } else { desired.content(key) },
                });
                if hook {
                    effects.push(create(key));
                }
            }
        }
    }
    if let Some(previous) = previous {
        for key in previous.objects().filter(|key| !desired.contains(key)) {
            if previous.hook(key).is_some() {
                continue;
            }
            if let ObjectObservation::Present {
                owner: live_owner,
                version,
                ..
            } = current(key)?
            {
                effects.push(Effect {
                    key: key.clone(),
                    kind: EffectKind::Prune,
                    owner: owner.clone(),
                    live_owner: live_owner.clone(),
                    precondition: WritePrecondition::Exact(version.clone()),
                    failed_hook: false,
                    content: None,
                });
            }
        }
    }
    admit_effects(effects)
}

fn observation<'a>(
    observed: &'a BTreeMap<ObjectKey, ObjectObservation>,
    key: &ObjectKey,
) -> Result<&'a ObjectObservation, DeployError> {
    observed.get(key).ok_or_else(|| {
        DeployError::new(
            crate::DeployErrorCode::Indeterminate,
            "A planned object is missing its current observation.",
        )
    })
}

/// API writes that the server applies only under the given precondition.
pub trait ConditionalApi {
    /// Issue one admitted write.
    ///
    /// # Errors
    /// Returns a conflict when the live object no longer satisfies the precondition.
    fn write(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
        body: Option<&[u8]>,
    ) -> Result<(), DeployError>;

    /// Write only `values` into one managed Secret. The server keeps every other key.
    ///
    /// # Errors
    /// Returns a conflict when the live object no longer satisfies the precondition.
    fn write_secret(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
        values: &BTreeMap<String, SecretValue>,
    ) -> Result<(), DeployError>;
}

/// Admitted writes for exact targets, payloads and versions.
#[derive(Default)]
pub struct EffectSet(BTreeMap<ObjectKey, EffectPermit>);

struct EffectPermit {
    owner: EffectOwner,
    steps: VecDeque<Step>,
}

struct Step {
    kind: EffectKind,
    expected: WritePrecondition,
    content: Option<Content>,
}

impl EffectSet {
    /// Retrieve the precondition for a listed write only.
    #[must_use]
    pub fn precondition(&self, key: &ObjectKey, kind: EffectKind) -> Option<&WritePrecondition> {
        self.0
            .get(key)?
            .steps
            .front()
            .and_then(|step| (step.kind == kind).then_some(&step.expected))
    }

    /// Issue one requested write only when its target, verb, order and payload are admitted.
    ///
    /// # Errors
    /// Refuses a write outside admission without calling the API, or returns its conflict.
    #[implements("FR-112-AC-3", "FR-112-AC-4", "FR-112-AC-5")]
    pub fn dispatch(
        &mut self,
        api: &mut impl ConditionalApi,
        key: &ObjectKey,
        kind: EffectKind,
        body: Option<&[u8]>,
    ) -> Result<(), DeployError> {
        let refused = || conflict("The deployment write is outside its admitted effects.");
        let step = self
            .0
            .get(key)
            .and_then(|permit| permit.steps.front())
            .filter(|step| step.kind == kind)
            .ok_or_else(refused)?;
        let content = body
            .map(|body| Content::parse(body, key.namespace()))
            .transpose()?;
        if content != step.content {
            return Err(refused());
        }
        api.write(key, kind, &step.expected, body)?;
        self.confirm(key, kind)
    }

    /// Whether every admitted write was confirmed.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.0.values().all(|permit| permit.steps.is_empty())
    }

    /// Advance a target after its conditional write is verified by the server.
    ///
    /// # Errors
    /// Refuses an unlisted or out-of-order write.
    pub fn confirm(&mut self, key: &ObjectKey, kind: EffectKind) -> Result<(), DeployError> {
        if self.precondition(key, kind).is_none() {
            return Err(conflict(
                "The deployment write is outside its admitted sequence.",
            ));
        }
        if let Some(permit) = self.0.get_mut(key) {
            permit.steps.pop_front();
        }
        Ok(())
    }
}

/// Resolve a complete set of proposed effects before allowing writes.
///
/// # Errors
/// Refuses foreign ownership, unguarded writes and conflicting effects.
#[implements("FR-112-AC-2", "FR-112-AC-3", "FR-112-AC-4", "FR-112-AC-5")]
pub fn admit_effects(effects: Vec<Effect>) -> Result<EffectSet, DeployError> {
    let mut allowed = BTreeMap::new();
    for effect in effects {
        let owned = effect.live_owner.as_ref() == Some(&effect.owner);
        let permitted = match (&effect.kind, &effect.precondition) {
            (EffectKind::Create, WritePrecondition::Absent) => effect.live_owner.is_none(),
            (EffectKind::Update | EffectKind::Prune, WritePrecondition::Exact(_)) => owned,
            (EffectKind::DeleteFailedHook, WritePrecondition::Exact(_)) => {
                owned && effect.key.kind == "Job" && effect.failed_hook
            }
            _ => false,
        };
        if !permitted {
            return Err(conflict(
                "A deployment write conflicts with observed resource ownership or state.",
            ));
        }
        let permit = allowed.entry(effect.key).or_insert_with(|| EffectPermit {
            owner: effect.owner.clone(),
            steps: VecDeque::new(),
        });
        let follows_cleanup = matches!(
            permit.steps.front(),
            Some(Step {
                kind: EffectKind::DeleteFailedHook,
                ..
            })
        ) && permit.steps.len() == 1
            && effect.kind == EffectKind::Create
            && permit.owner == effect.owner;
        if !permit.steps.is_empty() && !follows_cleanup {
            return Err(conflict(
                "Multiple deployment writes target the same object during preflight.",
            ));
        }
        permit.steps.push_back(Step {
            kind: effect.kind,
            expected: effect.precondition,
            content: effect.content,
        });
    }
    Ok(EffectSet(allowed))
}

/// One managed Secret declaration. References carry identities only.
#[derive(Clone, Eq, PartialEq)]
pub struct SecretDestination {
    /// Exact Secret object.
    pub key: ObjectKey,
    /// Owner authorized to issue the write.
    pub owner: EffectOwner,
    /// Declared key to non-secret source identity.
    pub keys: BTreeMap<String, String>,
}

/// Admitted conditional writes for managed Secrets, limited to their declared keys.
pub struct SecretWrites {
    effects: EffectSet,
    keys: BTreeMap<ObjectKey, BTreeSet<String>>,
}

/// Turn admitted destinations into one conditional write for each Secret.
///
/// # Errors
/// Refuses missing live evidence and an existing Secret with another or unknown owner.
#[implements("FR-113-AC-4", "FR-113-AC-5")]
pub fn plan_secret_writes(
    destinations: Vec<SecretDestination>,
    observed: &BTreeMap<ObjectKey, ObjectObservation>,
) -> Result<SecretWrites, DeployError> {
    let mut effects = Vec::new();
    let mut keys = BTreeMap::new();
    for destination in destinations {
        let (kind, live_owner, precondition) = match observation(observed, &destination.key)? {
            ObjectObservation::Absent => (EffectKind::Create, None, WritePrecondition::Absent),
            ObjectObservation::Present { owner, version, .. } => (
                EffectKind::Update,
                owner.clone(),
                WritePrecondition::Exact(version.clone()),
            ),
        };
        effects.push(Effect {
            key: destination.key.clone(),
            kind,
            owner: destination.owner,
            live_owner,
            precondition,
            failed_hook: false,
            content: None,
        });
        keys.insert(
            destination.key,
            destination.keys.into_keys().collect::<BTreeSet<_>>(),
        );
    }
    Ok(SecretWrites {
        effects: admit_effects(effects)?,
        keys,
    })
}

impl SecretWrites {
    /// Write the changed keys of one admitted Secret under its observed precondition.
    ///
    /// Without a changed key this completes the Secret without a write.
    ///
    /// # Errors
    /// Refuses another Secret or key without calling the API, or returns its conflict.
    #[implements("FR-113-AC-5")]
    pub fn dispatch(
        &mut self,
        api: &mut impl ConditionalApi,
        key: &ObjectKey,
        values: &BTreeMap<String, SecretValue>,
    ) -> Result<(), DeployError> {
        let refused = || conflict("The Secret write is outside its admitted keys.");
        let admitted = self.keys.get(key).ok_or_else(refused)?;
        if !values.keys().all(|name| admitted.contains(name)) {
            return Err(refused());
        }
        let step = self
            .effects
            .0
            .get(key)
            .and_then(|permit| permit.steps.front())
            .ok_or_else(refused)?;
        let kind = step.kind;
        if !values.is_empty() {
            api.write_secret(key, kind, &step.expected, values)?;
        }
        self.effects.confirm(key, kind)
    }

    /// Whether every admitted Secret was completed.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.effects.is_complete()
    }
}

/// Check planned managed Secret writers and shared registry credentials.
///
/// # Errors
/// Refuses external or incompatible writers for the same destination.
#[implements("FR-113-AC-3", "FR-113-AC-4")]
pub fn admit_secrets(
    destinations: Vec<SecretDestination>,
    reserved: &BTreeSet<ObjectKey>,
) -> Result<Vec<SecretDestination>, DeployError> {
    let mut unique: BTreeMap<ObjectKey, SecretDestination> = BTreeMap::new();
    for destination in destinations {
        let registry_valid = destination.owner != EffectOwner::Registry
            || (destination.key.name == "ghcr-creds"
                && destination.keys.len() == 1
                && destination.keys.contains_key(".dockerconfigjson"));
        if destination.key.kind != "Secret"
            || destination.keys.is_empty()
            || reserved.contains(&destination.key)
            || destination.key.name.starts_with(HELM_STORAGE)
            || !registry_valid
        {
            return Err(conflict(
                "A managed Secret destination is invalid or reserved.",
            ));
        }
        if let Some(previous) = unique.get(&destination.key) {
            if previous != &destination {
                return Err(conflict("Conflicting managed Secret writers."));
            }
        } else {
            unique.insert(destination.key.clone(), destination);
        }
    }
    Ok(unique.into_values().collect())
}
