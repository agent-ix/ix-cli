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
    sources: Vec<ClusterSecretSource>,
    generated: BTreeSet<String>,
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
struct Key {
    #[serde(rename = "secretKey")]
    name: String,
    env: Option<EnvironmentNames>,
    prompt: Option<String>,
    required: Option<bool>,
    generate: Option<Generator>,
    value_from: Option<ValueFrom>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum EnvironmentNames {
    One(String),
    Many(Vec<String>),
}

impl EnvironmentNames {
    fn valid(&self) -> bool {
        let names = match self {
            Self::One(name) => std::slice::from_ref(name),
            Self::Many(names) => names.as_slice(),
        };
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
enum Generator {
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
struct Registry {
    host: String,
    username: Option<String>,
    password_env: EnvironmentNames,
    required: Option<bool>,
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
            match declaration.kind {
                SecretKind::Opaque
                    if !declaration.keys.is_empty() && declaration.registries.is_empty() =>
                {
                    for key in declaration.keys {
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
                        let identity = serde_json::to_string(&key).map_err(|_| failure())?;
                        if keys.insert(key.name, identity).is_some() {
                            return Err(conflict(
                                "A chart declares multiple sources for one Secret key.",
                            ));
                        }
                    }
                }
                SecretKind::Registry
                    if declaration.keys.is_empty() && !declaration.registries.is_empty() =>
                {
                    if declaration
                        .registries
                        .iter()
                        .any(|registry| registry.host.is_empty() || !registry.password_env.valid())
                    {
                        return Err(failure());
                    }
                    let identity =
                        serde_json::to_string(&declaration.registries).map_err(|_| failure())?;
                    keys.insert(".dockerconfigjson".to_owned(), identity);
                }
                _ => return Err(failure()),
            }
            Ok(SecretContract {
                destination: SecretDestination {
                    key: object,
                    owner: EffectOwner::Release(owner.clone()),
                    keys,
                },
                sources,
                generated,
            })
        })
        .collect()
}
