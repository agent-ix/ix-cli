// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Operator-controlled source, locator and publisher bindings (FR-072).

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{CatalogError, CatalogErrorCode};

const MAX_LOCATOR_BYTES: usize = 4096;

macro_rules! identifier {
    ($(#[$doc:meta])* $name:ident, $code:ident, $description:literal) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            /// Validates the identifier grammar before constructing the value.
            ///
            /// # Errors
            /// Returns a typed failure for an invalid identifier.
            pub fn try_new(value: &str) -> Result<Self, CatalogError> {
                value.parse()
            }

            /// Returns the validated identifier spelling.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = CatalogError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_from(value.to_owned())
            }
        }

        impl TryFrom<String> for $name {
            type Error = CatalogError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                let valid = value.len() <= 64
                    && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                    && value.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    });
                if !valid {
                    return Err(CatalogError::new(CatalogErrorCode::$code, $description));
                }
                Ok(Self(value))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }
    };
}

identifier!(
    /// Identifies a single operator-configured catalog source.
    CatalogSourceId, SourceInvalid, "invalid catalog source identifier"
);
identifier!(
    /// The publisher claimed by index metadata and bound by source registration.
    PublisherId, SourceInvalid, "invalid catalog publisher identifier"
);
identifier!(
    /// Unqualified module name as declared in catalog discovery metadata.
    ModuleName, SelectionInvalid, "invalid catalog module name"
);
identifier!(
    /// Name of a contribution within a module and contribution category.
    ContributionName, IndexInvalid, "invalid contribution name"
);

identifier!(
    /// Command root that an index assigns to one of its modules.
    RootName, IndexInvalid, "invalid assigned command root"
);

/// Configured HTTPS locator with no user credentials, query or fragment.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String")]
pub struct HttpsEndpoint(String);

impl HttpsEndpoint {
    /// Validates and canonicalizes an HTTPS locator.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` for any disallowed URL.
    pub fn try_new(value: &str) -> Result<Self, CatalogError> {
        let invalid =
            || CatalogError::new(CatalogErrorCode::SourceInvalid, "invalid HTTPS locator");
        let url = Url::parse(value).map_err(|_| invalid())?;
        let authority = value
            .strip_prefix("https://")
            .and_then(|rest| rest.split('/').next());
        if value.len() > MAX_LOCATOR_BYTES
            || !authority.is_some_and(|authority| !authority.is_empty() && !authority.contains('@'))
            || value
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte == b'\\')
            || url.scheme() != "https"
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid());
        }
        let locator: String = url.into();
        if locator.len() > MAX_LOCATOR_BYTES {
            return Err(invalid());
        }
        Ok(Self(locator))
    }

    /// Returns the canonical HTTPS URL.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for HttpsEndpoint {
    type Error = CatalogError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(&value)
    }
}

/// Complete lowercase Git object ID for a pinned catalog commit.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String")]
pub struct GitRevision(String);

impl GitRevision {
    /// Validates the object ID without accepting mutable refs or abbreviations.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` for an invalid object ID.
    pub fn try_new(value: &str) -> Result<Self, CatalogError> {
        if !matches!(value.len(), 40 | 64)
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "Git catalog requires a full lowercase commit ID",
            ));
        }
        Ok(Self(value.to_owned()))
    }

    /// Returns the complete commit ID.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for GitRevision {
    type Error = CatalogError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(&value)
    }
}

/// Absolute local path eligible to serve as a catalog source.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "PathBuf")]
pub struct LocalCatalogPath(PathBuf);

impl LocalCatalogPath {
    /// Validates the configured path without reading it.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` for a relative, non-UTF-8, root-only or oversized path.
    pub fn try_new(path: &Path) -> Result<Self, CatalogError> {
        let usable_utf8 = path.to_str().is_some_and(|value| {
            value.len() <= MAX_LOCATOR_BYTES && !value.chars().any(char::is_control)
        });
        if !path.is_absolute() || path.file_name().is_none() || !usable_utf8 {
            return Err(CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "local catalog requires an absolute UTF-8 file path",
            ));
        }
        Ok(Self(path.to_owned()))
    }

    /// Returns the configured path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

impl TryFrom<PathBuf> for LocalCatalogPath {
    type Error = CatalogError;

    fn try_from(value: PathBuf) -> Result<Self, Self::Error> {
        Self::try_new(&value)
    }
}

/// Qualified secret reference for a private catalog, without any secret value.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String")]
pub struct CatalogCredentialRef(String);

impl CatalogCredentialRef {
    /// Validates the `namespace/key` reference accepted by the lookup port.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` for malformed reference text.
    pub fn try_new(reference: &str) -> Result<Self, CatalogError> {
        let name_valid = |part: &str| {
            part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && part.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'-' | b'_' | b'.')
                })
        };
        if reference.len() > 255
            || !reference
                .split_once('/')
                .is_some_and(|(namespace, key)| name_valid(namespace) && name_valid(key))
        {
            return Err(CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "invalid private catalog credential reference",
            ));
        }
        Ok(Self(reference.to_owned()))
    }

    /// Returns the qualified reference for the host's credential adapter.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CatalogCredentialRef {
    type Error = CatalogError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(&value)
    }
}

/// Distinguishes catalog provenance and picks the underlying transport.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum SourceLocation {
    /// Distribution-supplied official HTTPS registration.
    Official {
        /// Configured index endpoint.
        endpoint: HttpsEndpoint,
    },
    /// Operator-selected private HTTPS registration.
    Private {
        /// Configured index endpoint.
        endpoint: HttpsEndpoint,
        /// Optional source-bound authorization reference resolved at fetch time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<CatalogCredentialRef>,
    },
    /// Index inside an immutable Git revision, fetched over HTTPS.
    Git {
        /// Repository endpoint.
        repository: HttpsEndpoint,
        /// Full commit ID.
        revision: GitRevision,
    },
    /// Index already present as a local file.
    Local {
        /// Absolute configured index path.
        path: LocalCatalogPath,
    },
    /// Operator-selected HTTPS index.
    Https {
        /// Configured index endpoint.
        endpoint: HttpsEndpoint,
    },
}

/// A source registration supplied by the host's operator-controlled settings.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogSource {
    id: CatalogSourceId,
    publisher: PublisherId,
    location: SourceLocation,
}

impl CatalogSource {
    /// Binds a distinct source ID to a permitted publisher and exact locator.
    #[must_use]
    pub fn new(id: CatalogSourceId, publisher: PublisherId, location: SourceLocation) -> Self {
        Self {
            id,
            publisher,
            location,
        }
    }

    /// Registers the default-branch index for a public GitHub `owner/repo` name.
    ///
    /// # Errors
    /// Returns `catalog_source_invalid` for a malformed name or derived source ID.
    #[implements("FR-072-AC-4")]
    pub fn from_repository(reference: &str) -> Result<Self, CatalogError> {
        let invalid = || {
            CatalogError::new(
                CatalogErrorCode::SourceInvalid,
                "expected a GitHub owner/repo catalog reference",
            )
        };
        let reference = reference.to_ascii_lowercase();
        let (owner, repository) = reference.split_once('/').ok_or_else(invalid)?;
        let publisher = PublisherId::try_new(owner)?;
        if repository.is_empty()
            || matches!(repository, "." | "..")
            || !repository.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'_' | b'.')
            })
        {
            return Err(invalid());
        }
        let id =
            CatalogSourceId::try_new(&format!("{owner}-{}", repository.replace(['_', '.'], "-")))?;
        let endpoint = HttpsEndpoint::try_new(&format!(
            "https://raw.githubusercontent.com/{reference}/HEAD/ix-index.json"
        ))?;
        Ok(Self::new(id, publisher, SourceLocation::Https { endpoint }))
    }

    /// Returns the configured source ID.
    #[must_use]
    pub fn id(&self) -> &CatalogSourceId {
        &self.id
    }

    /// Returns the configured publisher binding.
    #[must_use]
    pub fn publisher(&self) -> &PublisherId {
        &self.publisher
    }

    /// Returns the configured transport and locator.
    #[must_use]
    pub fn location(&self) -> &SourceLocation {
        &self.location
    }
}
