// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Validated legacy identities and opaque source-bound storage addresses.

use std::{borrow::Cow, path::Path};

use ix_trace_rs::implements;
use sha2::{Digest, Sha256};

use crate::{SecretsError, SecretsErrorCode};

/// The legacy namespace and local name encoded as `plugin.secret`.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct LegacyId {
    qualified: Box<str>,
    separator: usize,
}

impl LegacyId {
    /// Parses a legacy ID without consulting the declarations or a backend.
    ///
    /// # Errors
    /// Returns [`SecretsErrorCode::IdInvalid`] for malformed IDs.
    #[implements("FR-078-AC-1")]
    pub fn try_new(qualified: &str) -> Result<Self, SecretsError> {
        let (namespace, _) = qualified
            .split_once('.')
            .filter(|(namespace, name)| valid_component(namespace) && valid_component(name))
            .ok_or(SecretsErrorCode::IdInvalid)?;
        if namespace.len() > 251 || qualified.len() > 255 {
            return Err(SecretsErrorCode::IdInvalid.into());
        }
        Ok(Self {
            qualified: qualified.into(),
            separator: namespace.len(),
        })
    }

    /// Returns the exact legacy keyring account and command spelling.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.qualified
    }

    pub(crate) fn parts(&self) -> (&str, &str) {
        let (namespace, remainder) = self.qualified.split_at(self.separator);
        (namespace, remainder.trim_start_matches('.'))
    }
}

pub(crate) fn valid_component(input: &str) -> bool {
    input.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && input
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// A catalog storage address derived from an already authorized source tuple.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogAddress(Box<str>);

impl CatalogAddress {
    /// Derives the stable address for a host-verified private source.
    ///
    /// The caller supplies its admitted canonical root and canonical source fields
    /// after confirming the current registration. This method only addresses storage.
    ///
    /// # Errors
    /// Returns [`SecretsErrorCode::IdInvalid`] if any required identity component is absent.
    #[implements("FR-083-AC-1", "FR-083-AC-2")]
    pub fn for_verified_source(
        user_root: &Path,
        source: &str,
        publisher: &str,
        endpoint: &str,
        reference: &str,
    ) -> Result<Self, SecretsError> {
        if !user_root.is_absolute() || [source, publisher, endpoint, reference].contains(&"") {
            return Err(SecretsErrorCode::IdInvalid.into());
        }
        let mut hash = Sha256::new();
        hash.update(b"ix-private-catalog-credential-v1\0");
        let root_bytes = root_bytes(user_root);
        for component in [
            root_bytes.as_ref(),
            source.as_bytes(),
            publisher.as_bytes(),
            endpoint.as_bytes(),
            reference.as_bytes(),
        ] {
            let len = u64::try_from(component.len()).map_err(|_| SecretsErrorCode::IdInvalid)?;
            hash.update(len.to_be_bytes());
            hash.update(component);
        }
        Ok(Self(format!("c-{}", hex::encode(hash.finalize())).into()))
    }

    pub(crate) fn key(&self) -> &str {
        &self.0
    }
}

#[cfg(unix)]
fn root_bytes(path: &Path) -> Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt;

    Cow::Borrowed(path.as_os_str().as_bytes())
}

#[cfg(windows)]
fn root_bytes(path: &Path) -> Cow<'_, [u8]> {
    use std::os::windows::ffi::OsStrExt;

    Cow::Owned(
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect(),
    )
}

#[cfg(not(any(unix, windows)))]
fn root_bytes(path: &Path) -> Cow<'_, [u8]> {
    Cow::Borrowed(path.as_os_str().as_encoded_bytes())
}

/// The destination for one stored credential.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CredentialAddress {
    /// An existing or declared IX legacy namespace entry.
    Legacy(LegacyId),
    /// An exact private catalog registration's separate address.
    Catalog(CatalogAddress),
}

impl CredentialAddress {
    pub(crate) fn keyring_parts(&self) -> (&'static str, &str) {
        match self {
            Self::Legacy(id) => ("ix-cli", id.as_str()),
            Self::Catalog(key) => ("ix-cli.catalog", key.key()),
        }
    }
}

/// One admitted declaration and its environment binding, if applicable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Declaration {
    address: CredentialAddress,
    environment: Option<Box<str>>,
}

impl Declaration {
    /// Binds a legacy declaration to its optional environment name.
    ///
    /// # Errors
    /// Returns [`SecretsErrorCode::EnvironmentInvalid`] for invalid variable names.
    pub fn legacy(id: LegacyId, environment: Option<&str>) -> Result<Self, SecretsError> {
        if environment.is_some_and(|name| name.is_empty() || name.contains(['\0', '='])) {
            return Err(SecretsErrorCode::EnvironmentInvalid.into());
        }
        Ok(Self {
            address: CredentialAddress::Legacy(id),
            environment: environment.map(Into::into),
        })
    }

    /// Declares a private catalog address with no ambient environment binding.
    #[must_use]
    pub fn catalog(address: CatalogAddress) -> Self {
        Self {
            address: CredentialAddress::Catalog(address),
            environment: None,
        }
    }

    /// Returns the credential's storage address.
    #[must_use]
    pub fn address(&self) -> &CredentialAddress {
        &self.address
    }

    /// Returns the exact environment binding, without its value.
    #[must_use]
    pub fn environment(&self) -> Option<&str> {
        self.environment.as_deref()
    }
}
