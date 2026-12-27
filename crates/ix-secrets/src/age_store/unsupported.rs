// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Fail-closed age adapter for targets without the required filesystem capabilities.

use std::path::Path;

use crate::events::Observation;

use super::{
    DeleteStatus, Presence, SecretFile, SecretValue, SecretsError, SecretsErrorCode, Store,
};

pub(super) fn get(
    _root: &Path,
    _file: &SecretFile<'_>,
) -> Result<Option<SecretValue>, SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

pub(super) fn status(_root: &Path, _file: &SecretFile<'_>) -> Result<Presence, SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

pub(super) fn preflight(_root: &Path, _store: Store) -> Result<(), SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

pub(super) fn set(
    _root: &Path,
    _file: &SecretFile<'_>,
    _value: &SecretValue,
    _cancelled: &dyn Fn() -> bool,
    _observation: &mut Observation<'_>,
) -> Result<(), SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

pub(super) fn delete(
    _root: &Path,
    _file: &SecretFile<'_>,
    _cancelled: &dyn Fn() -> bool,
    _observation: &mut Observation<'_>,
) -> Result<DeleteStatus, SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

pub(super) fn import(
    _root: &Path,
    _cancelled: &dyn Fn() -> bool,
    _observation: &mut Observation<'_>,
) -> Result<(), SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

/// Refusal of a takeover. Without one, the npm `ix` stays the writer.
pub(super) mod shared {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::super::SecretFile;
    use crate::events::Observation;
    use crate::policy::SharedWriter;
    use crate::{DeleteStatus, SecretValue, SecretsError, SecretsErrorCode};

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the signature is that of the supported adapter"
    )]
    pub(in crate::age_store) fn writer(_root: &Path) -> Result<SharedWriter, SecretsError> {
        Ok(SharedWriter::Npm)
    }

    pub(in crate::age_store) fn check_takeover(
        _root: &Path,
        _programs: Option<&OsStr>,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<(), SecretsError> {
        Err(SecretsErrorCode::AgeUnavailable.into())
    }

    pub(in crate::age_store) fn take_over(
        _root: &Path,
        _programs: Option<&OsStr>,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, SecretsError> {
        Err(SecretsErrorCode::AgeUnavailable.into())
    }

    pub(in crate::age_store) fn undo_takeover(
        _root: &Path,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, SecretsError> {
        Err(SecretsErrorCode::AgeUnavailable.into())
    }

    pub(in crate::age_store) fn preflight(
        _root: &Path,
        _programs: Option<&OsStr>,
    ) -> Result<(), SecretsError> {
        Err(SecretsErrorCode::AgeUnavailable.into())
    }

    pub(in crate::age_store) fn set(
        _root: &Path,
        _programs: Option<&OsStr>,
        _file: &SecretFile<'_>,
        _value: &SecretValue,
        _cancelled: &dyn Fn() -> bool,
        _observation: &mut Observation<'_>,
    ) -> Result<(), SecretsError> {
        Err(SecretsErrorCode::AgeUnavailable.into())
    }

    pub(in crate::age_store) fn delete(
        _root: &Path,
        _programs: Option<&OsStr>,
        _file: &SecretFile<'_>,
        _cancelled: &dyn Fn() -> bool,
        _observation: &mut Observation<'_>,
    ) -> Result<DeleteStatus, SecretsError> {
        Err(SecretsErrorCode::AgeUnavailable.into())
    }
}
