// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Catalog release metadata and exact identities shared with resolution locks.

use std::fmt;

use ix_trace_rs::implements;
use semver::{Version, VersionReq};
use serde::{Deserialize, Deserializer, Serialize};

use crate::index::index_invalid;
use crate::{
    CatalogError, CatalogSourceId, ContributionKind, ContributionName, ModuleName, PublisherId,
};

/// Qualified identity of a module across releases and installation scopes.
///
/// Marketplace representation pending the public module contract handover.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleId {
    /// Publisher bound by the operator's source registration.
    pub publisher: PublisherId,
    /// Module name within the publisher's namespace.
    pub name: ModuleName,
}

const MAX_MODULE_NAMESPACE_BYTES: usize = 64;

impl ModuleId {
    pub(crate) fn fits_storage_namespace(&self) -> bool {
        Self::components_fit_storage_namespace(&self.publisher, &self.name)
    }

    pub(crate) fn components_fit_storage_namespace(
        publisher: &PublisherId,
        name: &ModuleName,
    ) -> bool {
        let publisher = publisher.as_str().len();
        let length_digits = if publisher < 10 { 1 } else { 2 };
        // The individual identifiers are ASCII. ADR-001 adds two delimiters after `mod-`.
        "mod-".len() + length_digits + publisher + 2 + name.as_str().len()
            <= MAX_MODULE_NAMESPACE_BYTES
    }
}

impl fmt::Display for ModuleId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.publisher, self.name)
    }
}

/// Exact target OS and architecture, using Rust-style names.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct TargetPlatform(String);

impl TargetPlatform {
    /// Validates an `os/arch` pair.
    ///
    /// # Errors
    /// Rejects empty or malformed components.
    pub fn try_new(value: &str) -> Result<Self, CatalogError> {
        let valid_component = |part: &str| {
            part.len() <= 64
                && part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        };
        match value.split_once('/') {
            Some((os, arch)) if valid_component(os) && valid_component(arch) => {
                Ok(Self(value.to_owned()))
            }
            _ => Err(index_invalid("invalid artifact platform")),
        }
    }

    /// Returns the exact platform spelling.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for TargetPlatform {
    type Error = CatalogError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(&value)
    }
}

/// Lowercase SHA-256 digest of a published module artifact.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String")]
pub struct ArtifactDigest(String);

impl ArtifactDigest {
    /// Validates a `sha256:<hex>` digest.
    ///
    /// # Errors
    /// Rejects unsupported algorithms and malformed digests.
    pub fn try_new(value: &str) -> Result<Self, CatalogError> {
        match value.strip_prefix("sha256:") {
            Some(hex)
                if hex.len() == 64
                    && hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) =>
            {
                Ok(Self(value.to_owned()))
            }
            _ => Err(index_invalid("invalid artifact digest")),
        }
    }

    /// Returns the canonical digest with its algorithm prefix.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ArtifactDigest {
    type Error = CatalogError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(&value)
    }
}

/// Exact artifact selection. This value carries no verification evidence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactIdentity {
    /// Registered source ID.
    pub source: CatalogSourceId,
    /// Qualified module identity.
    pub module: ModuleId,
    /// Full version, including build metadata.
    pub version: Version,
    /// Exact artifact target.
    pub platform: TargetPlatform,
    /// Digest required for later verification.
    pub digest: ArtifactDigest,
}

/// Catalog artifact for one exact platform.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformArtifact {
    /// Exact artifact target.
    pub platform: TargetPlatform,
    /// Published artifact digest.
    pub digest: ArtifactDigest,
    /// Package path relative to the configured index location.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub location: Option<PackageLocation>,
}

/// Validated package locator relative to its configured catalog index.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String")]
pub struct PackageLocation(String);

impl PackageLocation {
    /// Borrows the source-relative package path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PackageLocation {
    type Error = CatalogError;

    #[implements("FR-116-AC-1")]
    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.len() > 1_024
            || !value.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            })
        {
            return Err(index_invalid("invalid source-relative artifact locator"));
        }
        Ok(Self(value))
    }
}

/// A release's requirement on another qualified module.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyRequirement {
    /// Module required by this release.
    pub module: ModuleId,
    /// Allowed dependency versions.
    pub version: VersionReq,
    /// Optional restriction on which registered source supplies this dependency.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub source: Option<CatalogSourceId>,
}

/// Identifies a named contribution within its module.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContributionKey {
    /// Host contribution category.
    pub kind: ContributionKind,
    /// Name within the category.
    pub name: ContributionName,
}

/// A named contribution on a qualified module.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContributionRef {
    /// Module that owns the referenced contribution.
    pub module: ModuleId,
    /// Requested contribution within that module.
    pub key: ContributionKey,
}

/// Catalog or lock declaration of a contribution and its members.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContributionDeclaration {
    /// Contribution declared by this module.
    pub key: ContributionKey,
    /// Contributions named by a profile or bundle.
    pub members: Vec<ContributionRef>,
}

/// Optional installation metadata for one advertised catalog version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogRelease {
    /// Artifacts available for exact platforms.
    pub artifacts: Vec<PlatformArtifact>,
    /// Direct module version and source requirements.
    pub dependencies: Vec<DependencyRequirement>,
    /// Named contributions and their membership.
    pub contributions: Vec<ContributionDeclaration>,
}

impl CatalogRelease {
    #[implements("FR-084-AC-1", "FR-084-AC-2")]
    pub(crate) fn validate(&mut self, advertised: &[ContributionKind]) -> Result<(), CatalogError> {
        self.artifacts
            .sort_unstable_by(|left, right| left.platform.cmp(&right.platform));
        self.dependencies
            .sort_unstable_by(|left, right| left.module.cmp(&right.module));
        if self.artifacts.is_empty()
            || self
                .artifacts
                .windows(2)
                .any(|pair| matches!(pair, [a, b] if a.platform == b.platform))
            || self
                .dependencies
                .windows(2)
                .any(|pair| matches!(pair, [a, b] if a.module == b.module))
            || !canonicalize_contributions(&mut self.contributions)
        {
            return Err(index_invalid("invalid marketplace release metadata"));
        }
        if self
            .dependencies
            .iter()
            .any(|item| !item.module.fits_storage_namespace())
            || self
                .members()
                .any(|member| !member.module.fits_storage_namespace())
        {
            return Err(index_invalid(
                "release reference exceeds the module storage namespace limit",
            ));
        }
        let mut kinds: Vec<_> = self
            .contributions
            .iter()
            .map(|entry| entry.key.kind)
            .collect();
        kinds.dedup();
        if kinds != advertised {
            return Err(index_invalid(
                "named and advertised contribution kinds differ",
            ));
        }
        Ok(())
    }

    pub(crate) fn members(&self) -> impl Iterator<Item = &ContributionRef> + Clone {
        self.contributions.iter().flat_map(|item| &item.members)
    }
}

pub(crate) fn canonicalize_contributions(contributions: &mut [ContributionDeclaration]) -> bool {
    contributions.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    if contributions.is_empty()
        || contributions
            .windows(2)
            .any(|pair| matches!(pair, [a, b] if a.key == b.key))
    {
        return false;
    }
    for declaration in contributions {
        declaration.members.sort_unstable();
        if declaration
            .members
            .windows(2)
            .any(|pair| matches!(pair, [a, b] if a == b))
            || declaration
                .members
                .iter()
                .any(|member| match declaration.key.kind {
                    ContributionKind::Bundle => member.key.kind == ContributionKind::Bundle,
                    ContributionKind::Profile => !matches!(
                        member.key.kind,
                        ContributionKind::Command
                            | ContributionKind::Server
                            | ContributionKind::Element
                    ),
                    ContributionKind::Command
                    | ContributionKind::Server
                    | ContributionKind::Element => true,
                })
        {
            return false;
        }
    }
    true
}

pub(crate) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}
