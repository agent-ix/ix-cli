// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Layered configuration reconciliation and provenance (FR-075).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use serde_json::Value;

use crate::schema::Document;
use crate::storage::{ConfigFile, check_namespace_parent, read_document};
use crate::{ConfigError, Environment, Namespace, NamespaceId};

/// Source of a configuration value or file incident.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum Origin {
    /// Setting supplied by the namespace declaration.
    Default,
    /// Selected user YAML.
    User,
    /// Project-local YAML.
    Project,
    /// A named invocation environment variable.
    Environment(&'static str),
    /// An explicit command-line flag.
    Flag,
}

impl Origin {
    /// Human-readable layer identifier without a setting value.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::User => "user",
            Self::Project => "project",
            Self::Environment(name) => name,
            Self::Flag => "flag",
        }
    }
}

/// Explicit setting flag admitted by the calling command.
pub struct FlagOverride<'a> {
    /// Dot-notated schema field.
    pub key: &'a str,
    /// Value to apply before validation.
    pub value: Value,
}

/// State of one observed namespace file.
#[derive(Debug)]
pub enum FileState {
    /// The path has no file.
    Absent,
    /// The mapping and its fields are valid.
    Valid,
    /// The file could not be read, decoded or validated.
    Invalid(ConfigError),
}

/// Observable configuration state at a single filesystem path.
#[derive(Debug)]
pub struct LayerFile {
    /// User or project authority.
    pub origin: Origin,
    /// Path corresponding to the observed file, including when absent.
    pub path: PathBuf,
    /// Outcome of the file observation.
    pub state: FileState,
}

/// Sanitized validation incident for a merged namespace.
#[derive(Debug)]
pub struct Incident {
    /// Layers associated with the failure, when available.
    pub origins: BTreeSet<Origin>,
    /// Value-free failure details.
    pub error: ConfigError,
}

/// One immutable resolved namespace with field origins and diagnostics.
pub struct ConfigSnapshot {
    namespace: NamespaceId,
    values: Document,
    raw_origins: BTreeMap<Vec<String>, Origin>,
    files: Vec<LayerFile>,
    incident: Option<Incident>,
}

impl ConfigSnapshot {
    /// The owner of all values in this snapshot.
    #[must_use]
    pub const fn namespace(&self) -> NamespaceId {
        self.namespace
    }

    /// Read a dot-notated value. An explicit null remains a value.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        let mut parts = key.split('.');
        let mut value = self.values.get(parts.next()?)?;
        for part in parts {
            value = value.as_object()?.get(part)?;
        }
        Some(value)
    }

    /// Read one top-level value whose name is not a path.
    pub(crate) fn value(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    /// The first failure of a file or of the merged values.
    pub(crate) fn into_error(self) -> Option<ConfigError> {
        self.files
            .into_iter()
            .find_map(|file| match file.state {
                FileState::Invalid(error) => Some(error),
                FileState::Absent | FileState::Valid => None,
            })
            .or_else(|| self.incident.map(|incident| incident.error))
    }

    /// Winning layers for a scalar or the contained leaves of a composite value.
    #[must_use]
    pub fn origins(&self, key: &str) -> BTreeSet<Origin> {
        let mut origins = BTreeSet::new();
        if let Some(value) = self.get(key) {
            let mut path = key.split('.').map(str::to_owned).collect::<Vec<_>>();
            visit_leaves(value, &mut path, &mut |path| {
                let candidates = matching_origins(&self.raw_origins, path);
                if candidates.is_empty() {
                    origins.insert(Origin::Default);
                }
                origins.extend(candidates);
            });
        }
        origins
    }

    /// Independent observations of user and configured project files.
    #[must_use]
    pub fn files(&self) -> &[LayerFile] {
        &self.files
    }

    /// Schema failure of the combined inputs that caused fallback to defaults.
    #[must_use]
    pub fn incident(&self) -> Option<&Incident> {
        self.incident.as_ref()
    }

    #[implements("FR-075-AC-2", "FR-075-AC-3", "FR-051-AC-1")]
    pub(crate) fn resolve(
        namespace: Namespace,
        user: PathBuf,
        project: Option<PathBuf>,
        env: &impl Environment,
        flags: &[FlagOverride<'_>],
    ) -> Result<Self, ConfigError> {
        let mut files = Vec::new();
        let mut merged = Document::new();
        let mut raw_origins = BTreeMap::new();
        for (path, origin) in
            std::iter::once((user, Origin::User)).chain(project.map(|path| (path, Origin::Project)))
        {
            let layer = if origin == Origin::User {
                check_namespace_parent(&path, namespace.id()).and_then(|()| read_document(&path))
            } else {
                read_document(&path)
            };
            let state = match layer {
                Ok(ConfigFile::Map(document)) => {
                    let state = match namespace.validate(document.clone()) {
                        Ok(_) => FileState::Valid,
                        Err(error) => FileState::Invalid(error),
                    };
                    merge(
                        &mut merged,
                        document,
                        &mut Vec::new(),
                        origin,
                        &mut raw_origins,
                    );
                    state
                }
                Ok(ConfigFile::Absent) => FileState::Absent,
                Ok(ConfigFile::Empty) => FileState::Invalid(ConfigError::InvalidYaml(path.clone())),
                Err(error) => FileState::Invalid(error),
            };
            files.push(LayerFile {
                origin,
                path,
                state,
            });
        }
        for (key, name) in namespace.bindings() {
            if let Some(value) = env.var(name).filter(|value| !value.is_empty()) {
                insert_overlay(
                    &mut merged,
                    &key,
                    namespace.environment_value(&key, &value.to_string_lossy()),
                    Origin::Environment(name),
                    &mut raw_origins,
                )?;
            }
        }
        for flag in flags {
            insert_overlay(
                &mut merged,
                &flag.key.split('.').collect::<Vec<_>>(),
                flag.value.clone(),
                Origin::Flag,
                &mut raw_origins,
            )?;
        }

        let (values, incident) = match namespace.validate(merged) {
            Ok(values) => (values, None),
            Err(error) => {
                let origins = match &error {
                    ConfigError::InvalidField { field, .. } => {
                        let path = field.split('.').map(str::to_owned).collect::<Vec<_>>();
                        matching_origins(&raw_origins, &path)
                    }
                    _ => BTreeSet::new(),
                };
                raw_origins.clear();
                (
                    namespace.validate(Document::new())?,
                    Some(Incident { origins, error }),
                )
            }
        };
        Ok(Self {
            namespace: namespace.id(),
            values,
            raw_origins,
            files,
            incident,
        })
    }
}

fn matching_origins(origins: &BTreeMap<Vec<String>, Origin>, path: &[String]) -> BTreeSet<Origin> {
    origins
        .range(path.to_vec()..)
        .take_while(|(candidate, _)| candidate.starts_with(path))
        .map(|(_, origin)| *origin)
        .collect()
}

fn visit_leaves(value: &Value, path: &mut Vec<String>, visit: &mut impl FnMut(&[String])) {
    if let Value::Object(map) = value
        && !map.is_empty()
    {
        for (key, value) in map {
            path.push(key.clone());
            visit_leaves(value, path, visit);
            path.pop();
        }
    } else {
        visit(path);
    }
}

fn insert_overlay(
    document: &mut Document,
    path: &[&str],
    value: Value,
    origin: Origin,
    origins: &mut BTreeMap<Vec<String>, Origin>,
) -> Result<(), ConfigError> {
    if path.iter().any(|segment| segment.is_empty()) {
        return Err(ConfigError::InvalidDeclaration(
            "configuration override path",
        ));
    }
    let mut overlay = Document::new();
    set_path(&mut overlay, path, value);
    merge(document, overlay, &mut Vec::new(), origin, origins);
    Ok(())
}

pub(crate) fn set_path(document: &mut Document, key: &[&str], value: Value) {
    if let Some((first, rest)) = key.split_first() {
        if rest.is_empty() {
            document.insert((*first).into(), value);
        } else {
            let entry = document
                .entry(*first)
                .or_insert_with(|| Value::Object(Document::new()));
            if !entry.is_object() {
                *entry = Value::Object(Document::new());
            }
            if let Value::Object(map) = entry {
                set_path(map, rest, value);
            }
        }
    }
}

fn merge(
    current: &mut Document,
    incoming: Document,
    prefix: &mut Vec<String>,
    origin: Origin,
    origins: &mut BTreeMap<Vec<String>, Origin>,
) {
    for (key, value) in incoming {
        prefix.push(key.clone());
        match (current.get_mut(&key), value) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                if !incoming.is_empty() {
                    origins.remove(prefix);
                    merge(existing, incoming, prefix, origin, origins);
                }
            }
            (_, value) => {
                let replaced = origins
                    .range(prefix.clone()..)
                    .take_while(|(path, _)| path.starts_with(prefix))
                    .map(|(path, _)| path.clone())
                    .collect::<Vec<_>>();
                for path in replaced {
                    origins.remove(&path);
                }
                visit_leaves(&value, prefix, &mut |path| {
                    origins.insert(path.to_vec(), origin);
                });
                current.insert(key, value);
            }
        }
        prefix.pop();
    }
}

pub(crate) fn unregistered(
    root: &Path,
    namespaces: &[Namespace],
) -> Result<Vec<PathBuf>, ConfigError> {
    let directory = root.join("config.d");
    let discovery_failed = |source| ConfigError::DiscoveryFailed {
        path: directory.clone(),
        source,
    };
    let entries = match directory.read_dir() {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(discovery_failed(error)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(discovery_failed)?.path();
        let Some(stem) = path.file_stem() else {
            continue;
        };
        if path
            .extension()
            .is_some_and(|extension| extension == "yaml")
            && !namespaces
                .iter()
                .any(|namespace| namespace.id().as_str() == stem && stem != "core")
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}
