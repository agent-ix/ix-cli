// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Fail-closed age adapter for targets without the required filesystem capabilities.

use std::path::Path;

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
) -> Result<(), SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

pub(super) fn delete(
    _root: &Path,
    _file: &SecretFile<'_>,
    _cancelled: &dyn Fn() -> bool,
) -> Result<DeleteStatus, SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}

pub(super) fn import(_root: &Path, _cancelled: &dyn Fn() -> bool) -> Result<(), SecretsError> {
    Err(SecretsErrorCode::AgeUnavailable.into())
}
