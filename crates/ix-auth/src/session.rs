// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host-keyed login sessions in the operator's configuration and credential store.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions};
use std::path::Path;

use ix_config::{CORE, ConfigRoots, ConfigStore, Environment, ErrorCode, FileState, Namespace};
use ix_secrets::{
    AgeStores, BackendMode, CredentialSource, Declaration, DeleteStatus, Keyring, LegacyId,
    SecretsError, SecretsErrorCode, Session, SystemKeyring, admitted_root,
};
use ix_trace_rs::implements;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::device::Tokens;
use crate::error::AuthError;
use crate::host::ServiceHost;

const SETTINGS: [Namespace; 1] = [CORE];
const HOSTS: &str = "auth.hosts";
const BACKEND_VARIABLE: &str = "IX_SECRETS_BACKEND";

/// Public facts about one session, stored apart from its tokens.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TokenMetadata {
    /// Milliseconds since the Unix epoch. Zero marks an incomplete session.
    expires_at: Number,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) audience: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    /// Host that owns the record. The npm entrypoint stores it as the operator typed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
}

impl TokenMetadata {
    pub(crate) fn complete(
        host: &ServiceHost,
        audience: String,
        scope: String,
        expiry: Timestamp,
    ) -> Self {
        Self {
            expires_at: expiry.as_millisecond().into(),
            audience: Some(audience),
            scope: Some(scope),
            host: Some(host.to_string()),
        }
    }

    pub(crate) fn incomplete(host: Option<String>) -> Self {
        Self {
            expires_at: 0.into(),
            audience: None,
            scope: None,
            host,
        }
    }

    /// Returns the expiry of a complete session.
    pub(crate) fn expiry(&self) -> Option<Timestamp> {
        self.expires_at
            .as_i64()
            .filter(|milliseconds| *milliseconds > 0)
            .and_then(|milliseconds| Timestamp::from_millisecond(milliseconds).ok())
    }

    pub(crate) fn host(&self) -> Option<ServiceHost> {
        self.host.as_deref().map(ServiceHost::recorded)
    }

    /// Names the owner, or the record's key when the record has no host.
    pub(crate) fn label(&self, slug: &str) -> String {
        self.host()
            .map_or_else(|| slug.to_owned(), |host| host.to_string())
    }

    /// Whether this record belongs to `host`. A record without a host belongs to its key.
    pub(crate) fn is_of(&self, host: &ServiceHost) -> bool {
        self.host().is_none_or(|owner| owner == *host)
    }
}

/// Session records by their host key.
pub(crate) trait Metadata {
    fn records(&self) -> Result<BTreeMap<String, TokenMetadata>, AuthError>;
    fn put(&self, slug: &str, record: &TokenMetadata) -> Result<(), AuthError>;
    /// Waits for the exclusive lock of one host. Dropping the file releases it.
    fn lock(&self, slug: &str) -> Result<File, AuthError>;
    /// Removes a record that is still `expected`.
    fn remove(&self, slug: &str, expected: &TokenMetadata) -> Result<(), AuthError>;
}

/// The operator's user configuration without project settings.
pub(crate) struct UserConfig(ConfigStore<'static>);

impl UserConfig {
    #[implements("FR-172-AC-8")]
    pub(crate) fn open(cwd: &Path, environment: &impl Environment) -> Result<Self, AuthError> {
        let roots = ConfigRoots::resolve(cwd, None, true, environment)?;
        Ok(Self(ConfigStore::new(roots, &SETTINGS)?))
    }

    /// Resolves `key`, or fails where a lenient reader would fall back to a default.
    fn read(&self, key: &str, environment: &impl Environment) -> Result<Option<Value>, AuthError> {
        let snapshot = self.0.snapshot(CORE.id().as_str(), environment, &[])?;
        for file in snapshot.files() {
            if let FileState::Invalid(error) = &file.state {
                return Err(error.into());
            }
        }
        if let Some(incident) = snapshot.incident() {
            return Err((&incident.error).into());
        }
        Ok(snapshot.get(key).cloned())
    }

    /// Opens the credential store that the operator selected for this invocation.
    pub(crate) fn credentials(
        &self,
        environment: &impl Environment,
    ) -> Result<Credentials<SystemKeyring>, AuthError> {
        let selected = |name: &str| {
            (name == BACKEND_VARIABLE)
                .then(|| environment.var(name))
                .flatten()
        };
        let backend = self.read("secretsBackend", &selected)?;
        let mode = backend
            .as_ref()
            .and_then(Value::as_str)
            .ok_or(SecretsErrorCode::EnvironmentInvalid)
            .map_err(SecretsError::from)?;
        Ok(credentials(
            BackendMode::try_from(mode)?,
            SystemKeyring,
            AgeStores::new(
                admitted_root(self.0.roots().user()),
                environment.var("IX_AGE_STORE"),
            )
            .with_program_path(environment.var("PATH")),
        ))
    }
}

impl Metadata for UserConfig {
    fn records(&self) -> Result<BTreeMap<String, TokenMetadata>, AuthError> {
        let records = self.read(HOSTS, &|_: &str| None)?;
        records
            .map_or(Ok(BTreeMap::new()), serde_json::from_value)
            .map_err(|_| AuthError::Configuration {
                code: "config_invalid",
                message: "The stored login sessions are invalid.".to_owned(),
            })
    }

    fn put(&self, slug: &str, record: &TokenMetadata) -> Result<(), AuthError> {
        let record = serde_json::to_string(record).map_err(std::io::Error::other)?;
        self.0
            .set(CORE.id().as_str(), &format!("{HOSTS}.{slug}"), &record)?;
        Ok(())
    }

    #[implements("FR-172-AC-10")]
    fn lock(&self, slug: &str) -> Result<File, AuthError> {
        let directory = self.0.roots().user().join("auth");
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
            builder.mode(0o700);
            options.mode(0o600);
        }
        builder
            .create(&directory)
            .and_then(|()| options.open(directory.join(format!("{slug}.lock"))))
            .and_then(|file| file.lock().map(|()| file))
            .map_err(AuthError::LockFailed)
    }

    fn remove(&self, slug: &str, expected: &TokenMetadata) -> Result<(), AuthError> {
        let expected = serde_json::to_value(expected).map_err(std::io::Error::other)?;
        self.0
            .check_entry(CORE.id().as_str(), HOSTS, slug, Some(&expected), true)
            .map_err(|error| match error.code() {
                ErrorCode::EditConflict => AuthError::SessionChanged,
                _ => error.into(),
            })
    }
}

/// A credential session whose declarations bind no environment variable.
pub(crate) type Credentials<K> = Session<K, fn(&str) -> Option<OsString>>;

pub(crate) fn credentials<K: Keyring>(
    mode: BackendMode,
    keyring: K,
    age: AgeStores,
) -> Credentials<K> {
    Session::new(mode, keyring, age, |_| None)
}

/// Result of clearing one host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Cleared {
    /// The host had no session.
    Absent,
    /// The session is gone from the selected store and the configuration.
    Removed,
    /// The record is gone, but the selected store held none of its tokens.
    TokensMissing,
}

/// Label of a recorded host and the result of clearing its session.
pub(crate) type ClearedHost = (String, Result<Cleared, AuthError>);

/// Login sessions of every host.
pub(crate) struct Sessions<M, K> {
    metadata: M,
    credentials: Credentials<K>,
}

struct TokenIds {
    access: Declaration,
    refresh: Declaration,
}

impl TokenIds {
    fn of(slug: &str) -> Result<Self, SecretsError> {
        let declaration = |kind: &str| {
            Declaration::legacy(
                LegacyId::try_new(&format!("core.auth-{kind}-token-{slug}"))?,
                None,
            )
        };
        Ok(Self {
            access: declaration("access")?,
            refresh: declaration("refresh")?,
        })
    }
}

impl<M: Metadata, K: Keyring> Sessions<M, K> {
    pub(crate) const fn new(metadata: M, credentials: Credentials<K>) -> Self {
        Self {
            metadata,
            credentials,
        }
    }

    pub(crate) fn records(&self) -> Result<BTreeMap<String, TokenMetadata>, AuthError> {
        self.metadata.records()
    }

    /// Confirms that `host` can store a session, without changing any state.
    #[implements("FR-172-AC-6", "FR-172-AC-7")]
    pub(crate) fn preflight(&self, host: &ServiceHost) -> Result<(), AuthError> {
        let slug = host.slug();
        if self
            .records()?
            .get(&slug)
            .is_some_and(|record| !record.is_of(host))
        {
            return Err(AuthError::HostConflict);
        }
        Ok(self
            .credentials
            .preflight_write(&TokenIds::of(&slug)?.access)?)
    }

    /// Replaces the session of `host`. An interruption leaves an incomplete record.
    #[implements("FR-172-AC-1", "FR-172-AC-3", "FR-172-AC-10")]
    pub(crate) fn save(
        &self,
        host: &ServiceHost,
        tokens: &Tokens,
        record: &TokenMetadata,
    ) -> Result<(), AuthError> {
        let slug = host.slug();
        let _lock = self.metadata.lock(&slug)?;
        self.preflight(host)?;
        let ids = TokenIds::of(&slug)?;
        self.metadata
            .put(&slug, &TokenMetadata::incomplete(Some(host.to_string())))?;
        match &tokens.refresh {
            Some(refresh) => self.credentials.set(&ids.refresh, refresh, &|| false)?,
            None => {
                self.credentials.delete(&ids.refresh, &|| false)?;
            }
        }
        self.credentials
            .set(&ids.access, &tokens.access, &|| false)?;
        self.metadata.put(&slug, record)
    }

    /// Clears `host`, also when only its tokens remain.
    #[implements("FR-172-AC-1", "FR-172-AC-5", "FR-172-AC-7", "FR-172-AC-10")]
    pub(crate) fn clear_host(&self, host: &ServiceHost) -> Result<Cleared, AuthError> {
        let slug = host.slug();
        match self.records()?.get(&slug) {
            Some(record) if record.is_of(host) => self.clear(&slug, record),
            Some(_) => Ok(Cleared::Absent),
            None => {
                let ids = TokenIds::of(&slug)?;
                for id in [&ids.access, &ids.refresh] {
                    if self.credentials.which(id)? != CredentialSource::Unset {
                        self.credentials.preflight_write(id)?;
                        let _lock = self.metadata.lock(&slug)?;
                        if self.records()?.contains_key(&slug) {
                            return Err(AuthError::SessionChanged);
                        }
                        self.delete_tokens(&ids)?;
                        return Ok(Cleared::Removed);
                    }
                }
                Ok(Cleared::Absent)
            }
        }
    }

    /// Clears every recorded session in key order and continues after a failure.
    #[implements("FR-172-AC-4")]
    pub(crate) fn clear_all(&self) -> Result<Vec<ClearedHost>, AuthError> {
        Ok(self
            .records()?
            .iter()
            .map(|(slug, record)| (record.label(slug), self.clear(slug, record)))
            .collect())
    }

    /// Clears the session that the caller selected as `record`.
    #[implements("FR-172-AC-9", "FR-172-AC-10")]
    fn clear(&self, slug: &str, record: &TokenMetadata) -> Result<Cleared, AuthError> {
        let ids = TokenIds::of(slug)?;
        self.credentials.preflight_write(&ids.access)?;
        let _lock = self.metadata.lock(slug)?;
        match self.records()?.get(slug) {
            None => return Ok(Cleared::Absent),
            Some(current) if current != record => return Err(AuthError::SessionChanged),
            Some(_) => {}
        }
        let complete = record.expiry().is_some();
        let marker = TokenMetadata::incomplete(record.host.clone());
        if complete {
            self.metadata.put(slug, &marker)?;
        }
        let deleted = self.delete_tokens(&ids)?;
        self.metadata
            .remove(slug, if complete { &marker } else { record })?;
        Ok(if complete && !deleted {
            Cleared::TokensMissing
        } else {
            Cleared::Removed
        })
    }

    /// Deletes both tokens and returns whether the store held either one.
    fn delete_tokens(&self, ids: &TokenIds) -> Result<bool, SecretsError> {
        let access = self.credentials.delete(&ids.access, &|| false)?;
        let refresh = self.credentials.delete(&ids.refresh, &|| false)?;
        Ok([access, refresh].contains(&DeleteStatus::Deleted))
    }
}
