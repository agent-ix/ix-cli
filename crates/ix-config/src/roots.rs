// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Select the invocation's configuration, project and cache roots (FR-075).

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ix_cli_kit::config::{self, Source};
use ix_trace_rs::implements;

use crate::{ConfigError, NamespaceId, Origin};

/// Read invocation environment inputs at a caller-controlled boundary.
pub trait Environment {
    /// Return the selected native environment value even if it is empty.
    fn var(&self, name: &str) -> Option<OsString>;
}

impl<F> Environment for F
where
    F: Fn(&str) -> Option<OsString>,
{
    fn var(&self, name: &str) -> Option<OsString> {
        self(name)
    }
}

/// Resolved invocation locations without any storage side effects.
#[derive(Debug, Clone)]
pub struct ConfigRoots {
    user: PathBuf,
    user_origin: Origin,
    project: Option<PathBuf>,
    cache: PathBuf,
}

impl ConfigRoots {
    /// Bind all roots using the supplied cwd, CLI and environment inputs.
    ///
    /// # Errors
    /// Returns an error if the config or cache root requires an unknown home.
    #[implements("FR-075-AC-1", "FR-047-AC-3")]
    pub fn resolve(
        cwd: &Path,
        flag: Option<&OsStr>,
        no_project: bool,
        env: &impl Environment,
    ) -> Result<Self, ConfigError> {
        let selected = config::resolve(
            flag.filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .map(Some),
            env.var("IX_CONFIG_ROOT")
                .filter(|value| !value.is_empty())
                .map(|value| ("IX_CONFIG_ROOT", Some(PathBuf::from(value)))),
            None,
            None,
        );
        let (user, user_origin, cache) = match selected.value {
            Some(path) => {
                let user = resolve_path(cwd, &path);
                let cache = user.join("cache");
                let origin = if selected.source == Source::Flag {
                    Origin::Flag
                } else {
                    Origin::Environment("IX_CONFIG_ROOT")
                };
                (user, origin, cache)
            }
            None => {
                let config_home = nonempty_path(env, "XDG_CONFIG_HOME");
                let cache_home = nonempty_path(env, "XDG_CACHE_HOME");
                let home = if config_home.is_none() || cache_home.is_none() {
                    nonempty_path(env, if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                        .or_else(home::home_dir)
                } else {
                    None
                };
                let origin = if config_home.is_some() {
                    Origin::Environment("XDG_CONFIG_HOME")
                } else {
                    Origin::Default
                };
                let user = base(config_home, home.as_deref(), ".config")
                    .ok_or(ConfigError::RootUnavailable("configuration"))?;
                let cache = base(cache_home, home.as_deref(), ".cache")
                    .ok_or(ConfigError::RootUnavailable("cache"))?;
                (resolve_path(cwd, &user), origin, resolve_path(cwd, &cache))
            }
        };
        Ok(Self {
            user,
            user_origin,
            project: (!no_project).then(|| cwd.join(".ix")),
            cache,
        })
    }

    /// Base directory for user configuration and legacy secret selection.
    #[must_use]
    pub fn user(&self) -> &Path {
        &self.user
    }

    /// Origin of the selected user root.
    #[must_use]
    pub fn user_origin(&self) -> &Origin {
        &self.user_origin
    }

    /// Project configuration directory when the layer is enabled.
    #[must_use]
    pub fn project(&self) -> Option<&Path> {
        self.project.as_deref()
    }

    /// Selected directory for application caches.
    #[must_use]
    pub fn cache(&self) -> &Path {
        &self.cache
    }

    /// Persistent file for a registered namespace under the selected user root.
    #[must_use]
    pub fn user_file(&self, id: NamespaceId) -> PathBuf {
        namespace_file(&self.user, id)
    }

    pub(crate) fn project_file(&self, id: NamespaceId) -> Option<PathBuf> {
        self.project().map(|root| namespace_file(root, id))
    }
}

pub(crate) fn namespace_file(root: &Path, id: NamespaceId) -> PathBuf {
    if id.as_str() == "core" {
        root.join("config.yaml")
    } else {
        root.join("config.d").join(format!("{id}.yaml"))
    }
}

fn nonempty_path(env: &impl Environment, variable: &str) -> Option<PathBuf> {
    env.var(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn base(xdg: Option<PathBuf>, home: Option<&Path>, fallback: &str) -> Option<PathBuf> {
    xdg.or_else(|| home.map(|home| home.join(fallback)))
        .map(|base| base.join("ix"))
}

fn resolve_path(cwd: &Path, path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in cwd.join(path).components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            other => resolved.push(other),
        }
    }
    resolved
}
