// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Resolve and write managed Secrets under their observed versions (FR-113).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use crate::credentials::{Declared, Generator, Key, Registry};
use crate::error::{conflict, unavailable};
use crate::kube::{Kube, object_version};
use crate::{
    ConditionalApi, CredentialRequirement, DeployError, DesiredRelease, EffectKind, EffectOwner,
    ObjectKey, ObjectObservation, SecretContract, SecretDestination, WritePrecondition,
    plan_secret_writes,
};

/// Annotation that names the owner of a managed Secret.
const OWNER: &str = "ix.agent-ix.org/owner";
const DOCKER_CONFIG: &str = ".dockerconfigjson";

/// Host sources of deployment credentials for one invocation.
pub trait CredentialSource {
    /// Read one environment name that a chart declares.
    ///
    /// # Errors
    /// Fails when the value is not text.
    fn environment(&mut self, name: &str) -> Result<Option<SecretValue>, DeployError>;

    /// Ask an interactive operator. Without a terminal there is no value.
    ///
    /// # Errors
    /// Fails when the terminal cannot be read or the operator cancels.
    fn prompt(&mut self, question: &str) -> Result<Option<SecretValue>, DeployError>;

    /// Read the token for image pulls from the container registry.
    ///
    /// # Errors
    /// Fails when the selected credential store cannot be read.
    fn registry_token(&mut self) -> Result<Option<SecretValue>, DeployError>;
}

/// Credential lookups of one invocation. Each answer of the operator is kept.
pub(crate) struct Credentials<'a> {
    source: &'a mut dyn CredentialSource,
    entered: BTreeMap<(ObjectKey, String), SecretValue>,
}

/// One admitted write that changes at least one key.
pub(crate) struct SecretChange {
    destination: SecretDestination,
    observed: ObjectObservation,
    values: BTreeMap<String, SecretValue>,
}

type Data = BTreeMap<String, Zeroizing<Vec<u8>>>;

struct Observed {
    state: ObjectObservation,
    data: Data,
}

impl<'a> Credentials<'a> {
    pub(crate) fn new(source: &'a mut dyn CredentialSource) -> Self {
        Self {
            source,
            entered: BTreeMap::new(),
        }
    }

    fn environment(&mut self, names: &[String]) -> Result<Option<SecretValue>, DeployError> {
        for name in names {
            if let Some(value) = self.source.environment(name)?
                && !value.expose_secret().trim().is_empty()
            {
                return Ok(Some(SecretValue::new(value.expose_secret().trim())));
            }
        }
        Ok(None)
    }

    /// Whether a declared source, or the present Secret, holds one required value.
    #[implements("FR-113-AC-1")]
    pub(crate) fn available(
        &mut self,
        kube: Kube<'_>,
        requirement: &CredentialRequirement,
    ) -> Result<bool, DeployError> {
        if is_registry_pull(requirement) {
            return Ok(self.source.registry_token()?.is_some());
        }
        if self.environment(&requirement.environment)?.is_some() {
            return Ok(true);
        }
        if let Some((object, key)) = &requirement.source {
            return Ok(read_key(kube, object, key)?.is_some());
        }
        if read_key(kube, &requirement.secret, &requirement.key)?.is_some() {
            return Ok(true);
        }
        let Some(question) = &requirement.prompt else {
            return Ok(false);
        };
        let Some(value) = self
            .source
            .prompt(question)?
            .filter(|value| !value.expose_secret().trim().is_empty())
        else {
            return Ok(false);
        };
        self.entered.insert(
            (requirement.secret.clone(), requirement.key.clone()),
            SecretValue::new(value.expose_secret().trim()),
        );
        Ok(true)
    }

    /// Resolve the managed Secrets of one release and keep those that must change.
    #[implements("FR-113-AC-3", "FR-113-AC-5")]
    pub(crate) fn changes(
        &mut self,
        kube: Kube<'_>,
        release: &DesiredRelease,
    ) -> Result<Vec<SecretChange>, DeployError> {
        let mut changes = Vec::new();
        for contract in release.secret_contracts() {
            let destination = contract.destination();
            let observed = observe(kube, destination)?;
            let values = self.contract(kube, contract, &observed.data)?;
            changes.extend(change(destination.clone(), observed, values));
        }
        if let Some(destination) = release.pull_destination()? {
            let observed = observe(kube, &destination)?;
            let token = self
                .source
                .registry_token()?
                .ok_or_else(|| missing(&destination.key, DOCKER_CONFIG))?;
            let document = docker_config([("ghcr.io", "_token", &token, Some("ix@ix.local"))]);
            let values = BTreeMap::from([(DOCKER_CONFIG.to_owned(), document)]);
            changes.extend(change(destination, observed, values));
        }
        Ok(changes)
    }

    fn contract(
        &mut self,
        kube: Kube<'_>,
        contract: &SecretContract,
        present: &Data,
    ) -> Result<BTreeMap<String, SecretValue>, DeployError> {
        let object = &contract.destination().key;
        match contract.declared() {
            Declared::Keys(keys) => {
                let existing = present.keys().cloned().collect::<BTreeSet<_>>();
                let generate = contract
                    .keys_to_generate(&existing)
                    .collect::<BTreeSet<_>>();
                let mut values = BTreeMap::new();
                for key in keys {
                    if let Some(value) = self.key(kube, object, key, present, &generate)? {
                        values.insert(key.name.clone(), value);
                    }
                }
                Ok(values)
            }
            Declared::Registries(registries) => {
                let mut entries = Vec::new();
                for registry in registries {
                    match self.environment(registry.password_env.names())? {
                        Some(password) => entries.push((registry, password)),
                        None if registry.required == Some(false) => {}
                        // The present login document stays as it is.
                        None if present.contains_key(DOCKER_CONFIG) => return Ok(BTreeMap::new()),
                        None => return Err(missing(object, DOCKER_CONFIG)),
                    }
                }
                if entries.is_empty() {
                    return Ok(BTreeMap::new());
                }
                let document =
                    docker_config(entries.iter().map(|(registry, password)| {
                        (&*registry.host, user(registry), password, None)
                    }));
                Ok(BTreeMap::from([(DOCKER_CONFIG.to_owned(), document)]))
            }
        }
    }

    fn key(
        &mut self,
        kube: Kube<'_>,
        object: &ObjectKey,
        key: &Key,
        present: &Data,
        generate: &BTreeSet<&str>,
    ) -> Result<Option<SecretValue>, DeployError> {
        if let Some(value) = self.environment(key.environment())? {
            return Ok(Some(value));
        }
        if let Some(source) = key.source() {
            return match read_key(kube, &source.object()?, source.key())? {
                Some(value) => Ok(Some(value)),
                None if key.required == Some(false) => Ok(None),
                None => Err(missing(object, &key.name)),
            };
        }
        if let Some(generator) = key
            .generate
            .as_ref()
            .filter(|_| generate.contains(key.name.as_str()))
        {
            return generated(generator).map(Some);
        }
        if present.contains_key(&key.name) || key.required == Some(false) {
            return Ok(None);
        }
        self.entered
            .get(&(object.clone(), key.name.clone()))
            .cloned()
            .map(Some)
            .ok_or_else(|| missing(object, &key.name))
    }
}

fn user(registry: &Registry) -> &str {
    registry
        .username
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("_token")
}

fn is_registry_pull(requirement: &CredentialRequirement) -> bool {
    requirement.secret.name() == "ghcr-creds"
        && requirement.key == DOCKER_CONFIG
        && requirement.environment.is_empty()
}

fn missing(object: &ObjectKey, key: &str) -> DeployError {
    unavailable(format!(
        "Required key {key} of Secret {}/{} has no available source.",
        object.namespace(),
        object.name()
    ))
}

fn docker_config<'v>(
    entries: impl IntoIterator<Item = (&'v str, &'v str, &'v SecretValue, Option<&'v str>)>,
) -> SecretValue {
    let auths = entries
        .into_iter()
        .map(|(host, user, password, email)| {
            let password = password.expose_secret();
            let login = Zeroizing::new(format!("{user}:{password}"));
            let mut entry = json!({
                "username": user, "password": password, "auth": STANDARD.encode(login.as_bytes()),
            });
            if let (Some(email), Some(entry)) = (email, entry.as_object_mut()) {
                entry.insert("email".to_owned(), email.into());
            }
            (host.to_owned(), entry)
        })
        .collect::<Map<_, _>>();
    SecretValue::new(json!({ "auths": auths }).to_string())
}

fn generated(generator: &Generator) -> Result<SecretValue, DeployError> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    aws_lc_rs::rand::fill(bytes.as_mut_slice())
        .map_err(|_| unavailable("Cannot generate a Secret value."))?;
    let hex = |bytes: &[u8]| {
        bytes.iter().fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
    };
    Ok(SecretValue::new(match generator {
        Generator::RandomHex => hex(bytes.as_slice()),
        Generator::Uuid => {
            let head = bytes
                .first_chunk()
                .ok_or_else(|| unavailable("Cannot generate a Secret value."))?;
            // Version and variant bits of a random UUID.
            let id = u128::from_be_bytes(*head) & !(0xf << 76 | 0x3 << 62) | 0x4 << 76 | 0x2 << 62;
            format!(
                "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
                id >> 96,
                id >> 80 & 0xffff,
                id >> 64 & 0xffff,
                id >> 48 & 0xffff,
                id & 0xffff_ffff_ffff
            )
        }
    }))
}

fn data(secret: &Value) -> Data {
    secret
        .get("data")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| {
            let value = STANDARD.decode(value.as_str()?).ok()?;
            Some((key.clone(), Zeroizing::new(value)))
        })
        .filter(|(_, value)| !value.is_empty())
        .collect()
}

fn read_key(
    kube: Kube<'_>,
    object: &ObjectKey,
    key: &str,
) -> Result<Option<SecretValue>, DeployError> {
    let Some(secret) = kube.read(&object.path())? else {
        return Ok(None);
    };
    data(&secret)
        .get(key)
        .map(|value| {
            std::str::from_utf8(value)
                .map(SecretValue::new)
                .map_err(|_| unavailable("A declared source Secret does not hold text."))
        })
        .transpose()
}

fn owner_name(owner: &EffectOwner) -> String {
    match owner {
        EffectOwner::Release(release) => {
            format!(
                "release/{}/{}",
                release.namespace(),
                release.name().as_str()
            )
        }
        EffectOwner::Registry => "registry".to_owned(),
    }
}

/// Observe one destination. A Secret without the expected owner refuses the plan.
#[implements("FR-113-AC-4")]
fn observe(kube: Kube<'_>, destination: &SecretDestination) -> Result<Observed, DeployError> {
    let key = &destination.key;
    let Some(secret) = kube.read(&key.path())? else {
        return Ok(Observed {
            state: ObjectObservation::Absent,
            data: Data::new(),
        });
    };
    let expected = owner_name(&destination.owner);
    let recorded = secret
        .pointer("/metadata/annotations")
        .and_then(|annotations| annotations.get(OWNER));
    if recorded.and_then(Value::as_str) != Some(&*expected) {
        return Err(conflict(format!(
            "Secret {}/{} has another owner. To let IX manage its declared keys, set its annotation {OWNER} to {expected}.",
            key.namespace(),
            key.name()
        )));
    }
    Ok(Observed {
        state: ObjectObservation::Present {
            owner: Some(destination.owner.clone()),
            version: object_version(&secret)
                .ok_or_else(|| unavailable("A managed Secret has no version."))?,
            failed_hook: false,
        },
        data: data(&secret),
    })
}

/// Refuse a release whose managed Secrets have another owner.
pub(crate) fn check_owners(kube: Kube<'_>, release: &DesiredRelease) -> Result<(), DeployError> {
    for contract in release.secret_contracts() {
        observe(kube, contract.destination())?;
    }
    if let Some(destination) = release.pull_destination()? {
        observe(kube, &destination)?;
    }
    Ok(())
}

fn change(
    destination: SecretDestination,
    observed: Observed,
    mut values: BTreeMap<String, SecretValue>,
) -> Option<SecretChange> {
    values.retain(|key, value| {
        observed.data.get(key).map(|present| present.as_slice())
            != Some(value.expose_secret().as_bytes())
    });
    (!values.is_empty()).then_some(SecretChange {
        destination,
        observed: observed.state,
        values,
    })
}

/// Issue the resolved changes, each under the version that was observed for it.
#[implements("FR-113-AC-5")]
pub(crate) fn write(kube: Kube<'_>, changes: Vec<SecretChange>) -> Result<(), DeployError> {
    for change in changes {
        let key = change.destination.key.clone();
        let mut api = SecretApi {
            kube,
            owner: owner_name(&change.destination.owner),
        };
        let observed = BTreeMap::from([(key.clone(), change.observed)]);
        plan_secret_writes(vec![change.destination], &observed)?.dispatch(
            &mut api,
            &key,
            &change.values,
        )?;
    }
    Ok(())
}

struct SecretApi<'a> {
    kube: Kube<'a>,
    owner: String,
}

impl ConditionalApi for SecretApi<'_> {
    fn write(
        &mut self,
        _key: &ObjectKey,
        _kind: EffectKind,
        _expected: &WritePrecondition,
        _body: Option<&[u8]>,
    ) -> Result<(), DeployError> {
        Err(conflict("A managed Secret writer admits Secret keys only."))
    }

    fn write_secret(
        &mut self,
        key: &ObjectKey,
        _kind: EffectKind,
        expected: &WritePrecondition,
        values: &BTreeMap<String, SecretValue>,
    ) -> Result<(), DeployError> {
        let data = values
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    Value::from(STANDARD.encode(value.expose_secret())),
                )
            })
            .collect::<Map<_, _>>();
        match expected {
            WritePrecondition::Absent => {
                let kind = if values.contains_key(DOCKER_CONFIG) {
                    "kubernetes.io/dockerconfigjson"
                } else {
                    "Opaque"
                };
                self.kube.create(
                    &key.collection(),
                    &json!({
                        "apiVersion": "v1",
                        "kind": "Secret",
                        "metadata": {
                            "name": key.name(),
                            "namespace": key.namespace().as_str(),
                            "labels": {"app.kubernetes.io/managed-by": "ix"},
                            "annotations": {OWNER: self.owner},
                        },
                        "type": kind,
                        "data": data,
                    }),
                )
            }
            WritePrecondition::Exact(version) => {
                self.kube
                    .merge(&key.path(), json!({ "data": data }), version)
            }
        }
        .map(drop)
    }
}
