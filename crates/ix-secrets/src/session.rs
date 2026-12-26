// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Invocation-scoped credential resolution and storage policy (FR-078).

use std::ffi::OsString;
use std::sync::OnceLock;

use ix_lifecycle::EventSink;
use ix_trace_rs::implements;

use crate::events::Observation;
use crate::policy::{BackendPlan, select_backend};
use crate::{
    AgeStores, BackendMode, CredentialAddress, Declaration, DeleteStatus, EntryChange, Keyring,
    Presence, SecretEvent, SecretReport, SecretValue, SecretsError, SecretsErrorCode,
};

impl TryFrom<&str> for BackendMode {
    type Error = SecretsError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "auto" => Ok(Self::Auto),
            "keyring" => Ok(Self::Keyring),
            "age-file" => Ok(Self::AgeFile),
            _ => Err(SecretsErrorCode::EnvironmentInvalid.into()),
        }
    }
}

/// The selected storage backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    /// The operating-system keyring.
    Keyring,
    /// Age file storage, shared or isolated under the current policy.
    AgeFile,
}

impl Backend {
    /// Returns the compatibility spelling used in metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keyring => "keyring",
            Self::AgeFile => "age-file",
        }
    }
}

/// The selected backend and any failed initial keyring probe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackendSelection {
    backend: Backend,
    fallback: Option<SecretsErrorCode>,
}

impl BackendSelection {
    /// Returns the selected backend.
    #[must_use]
    pub const fn backend(self) -> Backend {
        self.backend
    }

    /// Returns the reason auto mode selected age, if any.
    #[must_use]
    pub const fn fallback(self) -> Option<SecretsErrorCode> {
        self.fallback
    }
}

/// Metadata reporting the source that supplied a credential.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialSource {
    /// An explicit value provided by the authorized caller.
    Explicit,
    /// The declaration's environment override.
    Environment,
    /// The selected backend contained the value.
    Stored(Backend),
    /// The selected backend did not contain the value.
    Unset,
}

impl CredentialSource {
    /// Returns the compatibility spelling used in metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Environment => "env",
            Self::Stored(backend) => backend.as_str(),
            Self::Unset => "unset",
        }
    }
}

/// A resolved value and its safe source metadata.
#[derive(Debug)]
pub struct Resolved {
    /// The value for an authorized downstream operation.
    pub value: SecretValue,
    /// The origin of the value.
    pub source: CredentialSource,
}

/// The credential policy and lazy backend choice for one invocation.
pub struct Session<K, E> {
    mode: BackendMode,
    keyring: K,
    environment: E,
    age: AgeStores,
    selection: OnceLock<Result<BackendPlan<SecretsError>, SecretsError>>,
}

impl<K: Keyring, E: Fn(&str) -> Option<OsString>> Session<K, E> {
    /// Supplies invocation inputs without reading an environment variable or probing storage.
    #[must_use]
    pub const fn new(mode: BackendMode, keyring: K, age: AgeStores, environment: E) -> Self {
        Self {
            mode,
            keyring,
            environment,
            age,
            selection: OnceLock::new(),
        }
    }

    /// Selects or returns the fixed backend for this invocation.
    ///
    /// # Errors
    /// Returns pinned keyring errors or age selection errors.
    #[implements("FR-078-AC-2", "FR-078-AC-3", "FR-078-AC-7", "FR-078-AC-8")]
    pub fn selected_backend(&self) -> Result<BackendSelection, SecretsError> {
        let decide = |recorded| {
            select_backend(
                recorded,
                self.mode,
                || self.keyring.probe(),
                || self.age.selection().map(|_| ()),
            )
        };
        let plan = if let Some(recorded) = self.selection.get() {
            decide(Some(recorded.clone()))
        } else {
            self.selection.get_or_init(|| decide(None)).clone()
        }?;
        Ok(match plan {
            BackendPlan::Keyring => BackendSelection {
                backend: Backend::Keyring,
                fallback: None,
            },
            BackendPlan::AgeFile { fallback } => BackendSelection {
                backend: Backend::AgeFile,
                fallback: fallback.as_ref().map(SecretsError::code),
            },
        })
    }

    /// Resolves the declared credential for the calling operation.
    ///
    /// # Errors
    /// Returns validation or selected-backend errors. Catalog authorization must be stored.
    #[implements("FR-078-AC-1", "FR-078-AC-3", "FR-078-AC-5", "FR-083-AC-4")]
    pub fn resolve(
        &self,
        declaration: &Declaration,
        explicit: Option<SecretValue>,
    ) -> Result<Option<Resolved>, SecretsError> {
        if let Some(value) = explicit {
            if !matches!(declaration.address(), CredentialAddress::Legacy(_)) {
                return Err(SecretsErrorCode::IdInvalid.into());
            }
            return Ok(Some(Resolved {
                value,
                source: CredentialSource::Explicit,
            }));
        }
        if let Some(value) = self.environment_value(declaration)? {
            return Ok(Some(Resolved {
                value,
                source: CredentialSource::Environment,
            }));
        }
        let backend = self.selected_backend()?.backend();
        let value = match backend {
            Backend::Keyring => self.keyring.get(declaration.address())?,
            Backend::AgeFile => self.age.get(declaration.address())?,
        };
        Ok(value.map(|value| Resolved {
            value,
            source: CredentialSource::Stored(backend),
        }))
    }

    /// Reports the declaration's current resolution source without returning a value.
    ///
    /// # Errors
    /// Returns validation or selected-backend errors.
    #[implements("FR-078-AC-1", "FR-078-AC-3", "FR-078-AC-5", "FR-082-AC-1")]
    pub fn which(&self, declaration: &Declaration) -> Result<CredentialSource, SecretsError> {
        if self.environment_value(declaration)?.is_some() {
            return Ok(CredentialSource::Environment);
        }
        let backend = self.selected_backend()?.backend();
        let presence = match backend {
            Backend::Keyring => self.keyring.status(declaration.address())?,
            Backend::AgeFile => self.age.status(declaration.address())?,
        };
        Ok(match presence {
            Presence::Present => CredentialSource::Stored(backend),
            Presence::Absent => CredentialSource::Unset,
        })
    }

    /// Reports the resolution source and emits only its redacted completion.
    ///
    /// # Errors
    /// Returns the same validation and backend failures as the unobserved status read.
    #[implements("FR-207-AC-4", "FR-207-AC-5")]
    pub fn which_observed(
        &self,
        declaration: &Declaration,
        sink: &mut dyn EventSink<SecretEvent>,
    ) -> Result<CredentialSource, SecretsError> {
        let result = self.which(declaration);
        sink.emit(SecretEvent::Finished(SecretReport {
            source: result.as_ref().ok().copied(),
            error: result.as_ref().err().map(SecretsError::code),
            ..SecretReport::default()
        }));
        result
    }

    /// Checks an environment override and storage write authority before prompting.
    ///
    /// # Errors
    /// Returns a validation, environment-override or backend refusal.
    #[implements("FR-082-AC-2")]
    pub fn preflight_set(&self, declaration: &Declaration) -> Result<(), SecretsError> {
        if self.environment_overrides(declaration)? {
            return Err(SecretsErrorCode::EnvironmentOverride.into());
        }
        self.preflight_write(declaration)
    }

    /// Checks whether a declared environment binding currently provides a value.
    ///
    /// # Errors
    /// Returns an error for an invalid encoding in the bound variable.
    pub fn environment_overrides(&self, declaration: &Declaration) -> Result<bool, SecretsError> {
        Ok(self.environment_value(declaration)?.is_some())
    }

    /// Checks storage write authority without requiring a value or changing storage.
    ///
    /// # Errors
    /// Returns a typed backend refusal before a domain operation has side effects.
    #[implements("FR-080-AC-3")]
    pub fn preflight_write(&self, declaration: &Declaration) -> Result<(), SecretsError> {
        if self.selected_backend()?.backend() == Backend::AgeFile {
            self.age.preflight(declaration.address())?;
        }
        Ok(())
    }

    /// Stores a value after validating the declaration and current write authority.
    ///
    /// # Errors
    /// Returns a validation, policy, interruption or selected-backend error.
    #[implements("FR-082-AC-2")]
    pub fn set(
        &self,
        declaration: &Declaration,
        value: &SecretValue,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), SecretsError> {
        self.set_observed(declaration, value, cancelled, &mut |_| {})
    }

    /// Stores an entry and sends redacted lifecycle events to the supplied sink.
    ///
    /// # Errors
    /// Returns the validation, policy, interruption or backend failure from a set.
    pub fn set_observed(
        &self,
        declaration: &Declaration,
        value: &SecretValue,
        cancelled: &dyn Fn() -> bool,
        sink: &mut dyn EventSink<SecretEvent>,
    ) -> Result<(), SecretsError> {
        let mut observation = Observation::new(sink);
        let result = (|| {
            if self.environment_overrides(declaration)? {
                return Err(SecretsErrorCode::EnvironmentOverride.into());
            }
            self.write_entry(declaration, value, cancelled, &mut observation)
        })();
        observation.finish(&result);
        result
    }

    /// Stores a value even while an environment override is set.
    ///
    /// The override still ranks first when a later operation resolves the declaration.
    ///
    /// # Errors
    /// Returns a validation, policy, interruption or selected-backend error.
    #[implements("FR-067-AC-5")]
    pub fn replace(
        &self,
        declaration: &Declaration,
        value: &SecretValue,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), SecretsError> {
        self.replace_observed(declaration, value, cancelled, &mut |_| {})
    }

    /// Replaces stored data and emits the same lifecycle events as a set.
    ///
    /// # Errors
    /// Returns the validation, policy, interruption or backend failure of the replacement.
    pub fn replace_observed(
        &self,
        declaration: &Declaration,
        value: &SecretValue,
        cancelled: &dyn Fn() -> bool,
        sink: &mut dyn EventSink<SecretEvent>,
    ) -> Result<(), SecretsError> {
        let mut observation = Observation::new(sink);
        let result = self.write_entry(declaration, value, cancelled, &mut observation);
        observation.finish(&result);
        result
    }

    #[implements("FR-207-AC-2", "FR-207-AC-4")]
    fn write_entry(
        &self,
        declaration: &Declaration,
        value: &SecretValue,
        cancelled: &dyn Fn() -> bool,
        observation: &mut Observation<'_>,
    ) -> Result<(), SecretsError> {
        if value.expose_secret().is_empty() {
            return Err(SecretsErrorCode::EmptyValue.into());
        }
        let address = declaration.address();
        let selected = self.selected_backend();
        observation.backend(&selected);
        match selected?.backend() {
            Backend::Keyring if cancelled() => Err(SecretsErrorCode::Interrupted.into()),
            Backend::Keyring => self.keyring.set(address, value),
            Backend::AgeFile => {
                self.age.preflight(address)?;
                self.age.set(address, value, cancelled, observation)
            }
        }?;
        observation.entry(address, EntryChange::Stored);
        Ok(())
    }

    /// Removes a stored value independently of any resolution override.
    ///
    /// # Errors
    /// Returns a policy, interruption or selected-backend error.
    #[implements("FR-082-AC-3")]
    pub fn delete(
        &self,
        declaration: &Declaration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DeleteStatus, SecretsError> {
        self.delete_observed(declaration, cancelled, &mut |_| {})
    }

    /// Removes an entry and sends redacted lifecycle events to the supplied sink.
    ///
    /// # Errors
    /// Returns the policy, interruption or backend failure from a deletion.
    pub fn delete_observed(
        &self,
        declaration: &Declaration,
        cancelled: &dyn Fn() -> bool,
        sink: &mut dyn EventSink<SecretEvent>,
    ) -> Result<DeleteStatus, SecretsError> {
        let mut observation = Observation::new(sink);
        let result = (|| {
            let address = declaration.address();
            let selected = self.selected_backend();
            observation.backend(&selected);
            let deleted = match selected?.backend() {
                Backend::Keyring if cancelled() => Err(SecretsErrorCode::Interrupted.into()),
                Backend::Keyring => self.keyring.delete(address),
                Backend::AgeFile => self.age.delete(address, cancelled, &mut observation),
            }?;
            if deleted == DeleteStatus::Deleted {
                observation.entry(address, EntryChange::Deleted);
            }
            Ok(deleted)
        })();
        observation.finish(&result);
        result
    }

    /// Imports the legacy age store without probing or selecting a general backend.
    ///
    /// # Errors
    /// Returns an age selection or import failure.
    #[implements("FR-082-AC-4")]
    pub fn import_age(&self, cancelled: &dyn Fn() -> bool) -> Result<(), SecretsError> {
        self.import_age_observed(cancelled, &mut |_| {})
    }

    /// Imports age storage and reports the evidenced publication to the supplied sink.
    ///
    /// # Errors
    /// Returns the age selection or import failure.
    pub fn import_age_observed(
        &self,
        cancelled: &dyn Fn() -> bool,
        sink: &mut dyn EventSink<SecretEvent>,
    ) -> Result<(), SecretsError> {
        let mut observation = Observation::new(sink);
        let result = self.age.import(cancelled, &mut observation);
        observation.finish(&result);
        result
    }

    fn environment_value(
        &self,
        declaration: &Declaration,
    ) -> Result<Option<SecretValue>, SecretsError> {
        declaration
            .environment()
            .and_then(&self.environment)
            .map(|raw| {
                let value = raw
                    .into_string()
                    .map_err(|_| SecretsErrorCode::EnvironmentInvalid)?;
                Ok((!value.trim().is_empty()).then(|| SecretValue::new(value)))
            })
            .transpose()
            .map(Option::flatten)
    }
}
