// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Repository head reads, their cached result and the automatic policy (FR-140, FR-142).

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_config::{CORE, ConfigRoots, ConfigSnapshot, ConfigStore, Environment, UPDATE};
use ix_marketplace::{CatalogError, GitRevision, HttpsEndpoint, read_repository_head};
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::owner::REPOSITORY;
use crate::diagnostics::HostError;

const RECORD_FILE: &str = "update-check.json";
const RECORD_VERSION: u8 = 1;
const MAX_RECORD_BYTES: u64 = 4096;

/// Read the commit that Cargo would install now.
#[implements("FR-140-AC-2", "FR-140-AC-3")]
pub(crate) fn head(limit: Duration) -> Result<GitRevision, CatalogError> {
    read_repository_head(&HttpsEndpoint::try_new(REPOSITORY)?, limit)
}

/// Why the wall clock could not provide a Unix timestamp.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClockError {
    BeforeUnixEpoch,
}

/// Seconds since the Unix epoch.
pub(crate) fn now() -> Result<u64, ClockError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| ClockError::BeforeUnixEpoch)
}

/// The last attempted check. It informs a notice and authorizes nothing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckRecord {
    schema_version: u8,
    repository: String,
    installed: GitRevision,
    /// Head found by the last successful check.
    pub(crate) candidate: Option<GitRevision>,
    checked_at: u64,
}

impl CheckRecord {
    pub(crate) fn new(
        installed: GitRevision,
        candidate: Option<GitRevision>,
        checked_at: u64,
    ) -> Self {
        Self {
            schema_version: RECORD_VERSION,
            repository: REPOSITORY.to_owned(),
            installed,
            candidate,
            checked_at,
        }
    }

    /// Seconds since the check. A record from the future is never read.
    pub(crate) const fn age(&self, now: u64) -> u64 {
        now.saturating_sub(self.checked_at)
    }
}

/// Advisory check result under the selected cache root.
pub(crate) struct CheckCache(PathBuf);

/// A cache record that cannot be read as a valid current record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CacheError {
    Unreadable,
}

impl CheckCache {
    pub(crate) fn new(roots: &ConfigRoots) -> Self {
        Self(roots.cache().to_owned())
    }

    /// Read the record that applies to `installed`, or nothing.
    #[implements("FR-142-AC-4")]
    pub(crate) fn read(
        &self,
        installed: &GitRevision,
        now: u64,
    ) -> Result<Option<CheckRecord>, CacheError> {
        let path = self.0.join(RECORD_FILE);
        let record = match read_record(&path) {
            Ok(record) => record,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(CacheError::Unreadable),
        };
        if record.schema_version != RECORD_VERSION || record.repository != REPOSITORY {
            return Err(CacheError::Unreadable);
        }
        if record.installed != *installed {
            return Ok(None);
        }
        if record.checked_at > now {
            return Err(CacheError::Unreadable);
        }
        Ok(Some(record))
    }

    pub(crate) fn publish(&self, record: &CheckRecord) -> io::Result<()> {
        fs::create_dir_all(&self.0)?;
        let mut file = NamedTempFile::new_in(&self.0)?;
        file.write_all(&serde_json::to_vec(record)?)?;
        file.persist(self.0.join(RECORD_FILE))?;
        Ok(())
    }
}

fn read_record(path: &Path) -> io::Result<CheckRecord> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |length| length > MAX_RECORD_BYTES) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// Why automatic checks do not run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Inactive {
    Offline,
    Ci,
    Disabled,
}

impl Inactive {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "inactive offline",
            Self::Ci => "inactive in CI",
            Self::Disabled => "disabled by settings",
        }
    }
}

/// Resolved policy for automatic checks and installation.
#[derive(Debug)]
pub(crate) struct Policy {
    /// Seconds between checks, or the reason that none run.
    pub(crate) checks: Result<u64, Inactive>,
    /// Whether the operator allows installation without `ix update`.
    pub(crate) opt_in: bool,
    /// Whether the operator's own settings also enable checks.
    pub(crate) operator_checks: bool,
    /// Namespaces whose invalid input fell back to defaults.
    pub(crate) invalid: Vec<&'static str>,
}

impl Policy {
    /// Resolve the policy for one invocation.
    #[implements("FR-142-AC-2", "FR-142-AC-5")]
    pub(crate) fn resolve(
        args: &ArgMatches,
        roots: &ConfigRoots,
        env: &impl Environment,
    ) -> Result<Self, HostError> {
        let mut invalid = Vec::new();
        let schemas = [CORE];
        let store = ConfigStore::new(roots.clone(), &schemas)?;
        let core = store.snapshot(CORE.id().as_str(), env, &[])?;
        if core.incident().is_some() {
            invalid.push(CORE.id().as_str());
        }
        let enabled = checks_enabled(&core, env);
        let interval = core
            .get("updateCheck.intervalHours")
            .and_then(serde_json::Value::as_u64);
        let checks = if offline(args) || env.var("CARGO_NET_OFFLINE").is_some_and(|v| v == "true") {
            Err(Inactive::Offline)
        } else if in_ci(env) {
            Err(Inactive::Ci)
        } else {
            interval
                .filter(|_| enabled)
                .map(|hours| hours.saturating_mul(3600))
                .ok_or(Inactive::Disabled)
        };

        // A project or an overridden root cannot replace the operator's binary,
        // so both settings must also hold without them.
        let default_env = |name: &str| -> Option<OsString> {
            (name != "IX_CONFIG_ROOT").then(|| env.var(name)).flatten()
        };
        let (opt_in, operator_checks) = match std::env::current_dir()
            .ok()
            .and_then(|cwd| ConfigRoots::resolve(&cwd, None, true, &default_env).ok())
        {
            Some(default_roots) => {
                let schemas = [CORE, UPDATE];
                let store = ConfigStore::new(default_roots, &schemas)?;
                let update = store.snapshot(UPDATE.id().as_str(), env, &[])?;
                if update.incident().is_some() {
                    invalid.push(UPDATE.id().as_str());
                }
                let core = store.snapshot(CORE.id().as_str(), env, &[])?;
                let auto_install = env
                    .var("IX_UPDATE_AUTO_INSTALL")
                    .and_then(|value| value.into_string().ok())
                    .map(|value| value == "true")
                    .unwrap_or_else(|| is_true(&update, "autoInstall"));
                (
                    auto_install,
                    core.incident().is_none() && checks_enabled(&core, env),
                )
            }
            None => (false, false),
        };
        Ok(Self {
            checks,
            opt_in,
            operator_checks,
            invalid,
        })
    }
}

/// An invalid file resolves to defaults, which must not undo a disabling environment value.
fn checks_enabled(core: &ConfigSnapshot, env: &impl Environment) -> bool {
    is_true(core, "updateCheck.enabled")
        && env
            .var("IX_UPDATE_CHECK")
            .is_none_or(|value| value.is_empty() || value == "true")
}

fn is_true(snapshot: &ConfigSnapshot, field: &str) -> bool {
    snapshot.get(field).and_then(serde_json::Value::as_bool) == Some(true)
}

/// Whether the selected route asked for offline work.
pub(crate) fn offline(args: &ArgMatches) -> bool {
    args.try_get_one::<bool>("offline").ok().flatten() == Some(&true)
}

fn in_ci(env: &impl Environment) -> bool {
    env.var("CI")
        .is_some_and(|value| !value.is_empty() && value != "0" && value != "false")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use ix_trace_rs::trace;

    use super::*;

    fn revision(digit: char) -> GitRevision {
        GitRevision::try_new(&digit.to_string().repeat(40)).unwrap()
    }

    #[trace("FR-142-AC-4")]
    #[test]
    fn only_a_wellformed_record_for_this_installation_applies() {
        let directory = tempfile::tempdir().unwrap();
        let cache = CheckCache(directory.path().join("cache"));
        let installed = revision('1');
        assert_eq!(cache.read(&installed, 100), Ok(None));

        let record = CheckRecord::new(installed.clone(), Some(revision('2')), 100);
        cache.publish(&record).unwrap();
        assert_eq!(cache.read(&installed, 160), Ok(Some(record.clone())));
        assert_eq!(record.age(160), 60);
        assert_eq!(
            cache.read(&installed, 99),
            Err(CacheError::Unreadable),
            "a future record"
        );
        assert_eq!(cache.read(&revision('3'), 160), Ok(None), "another commit");

        let path = cache.0.join(RECORD_FILE);
        let valid = serde_json::to_value(&record).unwrap();
        for (member, value) in [
            ("repository", serde_json::json!("https://example.test/ix")),
            ("schema_version", serde_json::json!(2)),
            ("candidate", serde_json::json!("not a commit")),
            ("unknown", serde_json::json!(true)),
        ] {
            let mut changed = valid.clone();
            changed
                .as_object_mut()
                .unwrap()
                .insert(member.into(), value);
            fs::write(&path, changed.to_string()).unwrap();
            assert_eq!(
                cache.read(&installed, 160),
                Err(CacheError::Unreadable),
                "{member}"
            );
        }
        fs::write(&path, format!("{valid}{}", " ".repeat(8192))).unwrap();
        assert_eq!(
            cache.read(&installed, 160),
            Err(CacheError::Unreadable),
            "an oversized record"
        );
    }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod recovery_tests;
