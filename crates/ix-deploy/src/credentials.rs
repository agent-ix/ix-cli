// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Parse chart Secret declarations without obtaining credential values (FR-113).

use std::collections::{BTreeMap, BTreeSet};

use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::error::{conflict, invalid};
use crate::{DeployError, EffectOwner, ObjectKey, ReleaseKey, SecretDestination};

/// A Secret key destination with its source declarations and release authority.
pub struct SecretContract {
    destination: SecretDestination,
    declared: Declared,
    sources: Vec<ClusterSecretSource>,
    generated: BTreeSet<String>,
    required: Vec<CredentialRequirement>,
}

/// One value that a declared source must supply before the first effect.
///
/// It names sources only and never carries a value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialRequirement {
    /// Managed Secret that receives the value.
    pub secret: ObjectKey,
    /// Key in that Secret.
    pub key: String,
    /// Admitted environment names, in priority order.
    pub environment: Vec<String>,
    /// Admitted cluster Secret and key, used when no environment name is set.
    pub source: Option<(ObjectKey, String)>,
    /// Question for an interactive terminal, when the value can be entered there.
    pub prompt: Option<String>,
}

impl CredentialRequirement {
    /// Whether the registry token of the host supplies this value.
    pub(crate) fn is_registry_pull(&self) -> bool {
        self.secret.name() == "ghcr-creds"
            && self.key == ".dockerconfigjson"
            && self.environment.is_empty()
    }
}

impl SecretContract {
    /// The exact Secret writer and its declared key set.
    #[must_use]
    pub const fn destination(&self) -> &SecretDestination {
        &self.destination
    }

    /// Declared generator keys that the observed Secret does not already hold.
    ///
    /// An existing key keeps its value, so a retry never regenerates it.
    #[implements("FR-110-AC-3")]
    pub fn keys_to_generate<'a>(
        &'a self,
        existing: &'a BTreeSet<String>,
    ) -> impl Iterator<Item = &'a str> {
        self.generated.difference(existing).map(String::as_str)
    }

    /// Keys that the chart marks as required and does not generate.
    #[must_use]
    pub fn requirements(&self) -> &[CredentialRequirement] {
        &self.required
    }

    /// Declared sources of each value, without a value.
    pub(crate) const fn declared(&self) -> &Declared {
        &self.declared
    }

    /// Whether a value can come from the host environment, the cluster or the registry.
    ///
    /// Generated and prompted values do not count.
    pub(crate) fn reads_operator_sources(&self) -> bool {
        match &self.declared {
            Declared::Keys(keys) => {
                keys.iter()
                    .any(|key| !key.environment().is_empty() || key.source().is_some())
                    || self
                        .required
                        .iter()
                        .any(CredentialRequirement::is_registry_pull)
            }
            Declared::Registries(_) => true,
        }
    }

    pub(crate) fn cluster_sources(&self) -> &[ClusterSecretSource] {
        &self.sources
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClusterSecretSource {
    namespace: Namespace,
    name: String,
    key: String,
}

impl ClusterSecretSource {
    pub(crate) fn object(&self) -> Result<ObjectKey, DeployError> {
        ObjectKey::try_new("v1", "Secret", self.namespace.clone(), &self.name)
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    secrets: Vec<Declaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    name: String,
    namespace: Option<String>,
    #[serde(rename = "type", default)]
    kind: SecretKind,
    #[serde(default)]
    keys: Vec<Key>,
    #[serde(default)]
    registries: Vec<Registry>,
}

/// Sources that a chart declares for one Secret.
pub(crate) enum Declared {
    /// Independent keys.
    Keys(Vec<Key>),
    /// Entries of one registry login document.
    Registries(Vec<Registry>),
}

#[derive(Default, Deserialize)]
enum SecretKind {
    #[default]
    #[serde(rename = "opaque")]
    Opaque,
    #[serde(rename = "dockerconfigjson")]
    Registry,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Key {
    #[serde(rename = "secretKey")]
    pub(crate) name: String,
    env: Option<EnvironmentNames>,
    prompt: Option<String>,
    pub(crate) required: Option<bool>,
    pub(crate) generate: Option<Generator>,
    value_from: Option<ValueFrom>,
}

impl Key {
    /// Environment names in priority order.
    pub(crate) fn environment(&self) -> &[String] {
        self.env.as_ref().map_or(&[], EnvironmentNames::names)
    }

    /// Declared cluster source.
    pub(crate) fn source(&self) -> Option<&ClusterSecretSource> {
        self.value_from.as_ref().map(|from| &from.secret_key_ref)
    }

    /// What a declared source must supply, unless this key is generated or optional.
    fn requirement(
        &self,
        secret: &ObjectKey,
    ) -> Result<Option<CredentialRequirement>, DeployError> {
        if self.generate.is_some() || self.required == Some(false) {
            return Ok(None);
        }
        let source = match &self.value_from {
            Some(source) => {
                let source = &source.secret_key_ref;
                Some((source.object()?, source.key().to_owned()))
            }
            None => None,
        };
        Ok(Some(CredentialRequirement {
            secret: secret.clone(),
            key: self.name.clone(),
            environment: self.environment().to_vec(),
            source,
            prompt: Some(
                self.prompt
                    .clone()
                    .filter(|prompt| !prompt.trim().is_empty())
                    .unwrap_or_else(|| format!("Enter value for {}", self.name)),
            ),
        }))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum EnvironmentNames {
    One(String),
    Many(Vec<String>),
}

impl EnvironmentNames {
    pub(crate) fn names(&self) -> &[String] {
        match self {
            Self::One(name) => std::slice::from_ref(name),
            Self::Many(names) => names.as_slice(),
        }
    }

    fn valid(&self) -> bool {
        let names = self.names();
        !names.is_empty()
            && names.iter().all(|name| {
                name.len() <= 128
                    && name
                        .as_bytes()
                        .first()
                        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            })
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Generator {
    #[serde(rename = "randomHex32")]
    RandomHex,
    #[serde(rename = "uuidV4")]
    Uuid,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ValueFrom {
    secret_key_ref: ClusterSecretSource,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Registry {
    pub(crate) host: String,
    pub(crate) username: Option<String>,
    pub(crate) password_env: EnvironmentNames,
    pub(crate) required: Option<bool>,
}

pub(crate) fn key_is_valid(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 253
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// Parse declarations and bind all writes to the admitted consumer namespace.
///
/// # Errors
/// Refuses malformed declarations, duplicate keys and unsupported source types.
#[implements("FR-113-AC-1", "FR-113-AC-2", "FR-113-AC-4")]
pub(crate) fn parse(
    bytes: &[u8],
    owner: &ReleaseKey,
    scope: &Namespace,
) -> Result<Vec<SecretContract>, DeployError> {
    let failure = || invalid("A chart Secret contract is malformed.");
    let parsed: File = yaml_serde::from_slice(bytes).map_err(|_| failure())?;
    let mut seen = BTreeSet::new();
    parsed
        .secrets
        .into_iter()
        .map(|declaration| {
            let object = ObjectKey::try_new("v1", "Secret", scope.clone(), &declaration.name)?;
            if !seen.insert(object.clone()) {
                return Err(conflict(
                    "A chart declares multiple writers for one Secret.",
                ));
            }
            // An explicit source/image namespace selection binds destination authority.
            // The legacy declaration namespace is parsed for validity but does not add a write scope.
            if let Some(namespace) = declaration.namespace.as_deref().map(str::trim)
                && !namespace.is_empty()
                && Namespace::try_new(namespace).is_err()
            {
                return Err(failure());
            }
            let mut keys = BTreeMap::new();
            let mut sources = Vec::new();
            let mut generated = BTreeSet::new();
            let mut required = Vec::new();
            let declared =
                match declaration.kind {
                    SecretKind::Opaque
                        if !declaration.keys.is_empty() && declaration.registries.is_empty() =>
                    {
                        for key in &declaration.keys {
                            if !key_is_valid(&key.name)
                                || key.env.as_ref().is_some_and(|env| !env.valid())
                            {
                                return Err(failure());
                            }
                            if let Some(source) = &key.value_from {
                                source.secret_key_ref.object()?;
                                if !key_is_valid(source.secret_key_ref.key()) {
                                    return Err(failure());
                                }
                                if key.env.is_none() {
                                    sources.push(source.secret_key_ref.clone());
                                }
                            }
                            if key.generate.is_some() {
                                generated.insert(key.name.clone());
                            }
                            required.extend(key.requirement(&object)?);
                            let identity = serde_json::to_string(key).map_err(|_| failure())?;
                            if keys.insert(key.name.clone(), identity).is_some() {
                                return Err(conflict(
                                    "A chart declares multiple sources for one Secret key.",
                                ));
                            }
                        }
                        Declared::Keys(declaration.keys)
                    }
                    SecretKind::Registry
                        if declaration.keys.is_empty() && !declaration.registries.is_empty() =>
                    {
                        if declaration.registries.iter().any(|registry| {
                            registry.host.is_empty() || !registry.password_env.valid()
                        }) {
                            return Err(failure());
                        }
                        required.extend(
                            declaration
                                .registries
                                .iter()
                                .filter(|registry| registry.required != Some(false))
                                .map(|registry| CredentialRequirement {
                                    secret: object.clone(),
                                    key: ".dockerconfigjson".to_owned(),
                                    environment: registry.password_env.names().to_vec(),
                                    source: None,
                                    prompt: None,
                                }),
                        );
                        let identity = serde_json::to_string(&declaration.registries)
                            .map_err(|_| failure())?;
                        keys.insert(".dockerconfigjson".to_owned(), identity);
                        Declared::Registries(declaration.registries)
                    }
                    _ => return Err(failure()),
                };
            Ok(SecretContract {
                declared,
                destination: SecretDestination {
                    key: object,
                    owner: EffectOwner::Release(owner.clone()),
                    keys,
                },
                sources,
                generated,
                required,
            })
        })
        .collect()
}
