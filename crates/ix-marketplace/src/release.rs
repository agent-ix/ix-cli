// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Catalog release metadata and exact identities shared with resolution locks.

use ix_trace_rs::implements;
use semver::{Version, VersionReq};
use serde::{Deserialize, Deserializer, Serialize};

use crate::index::index_invalid;
use crate::{
    CatalogError, CatalogSourceId, ContributionKind, ContributionName, ContributionRef, ModuleId,
};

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

/// Public GitHub release that holds the packages of one module version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, try_from = "PackageReleaseFields")]
pub struct PackageRelease {
    repository: String,
    tag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageReleaseFields {
    repository: String,
    tag: String,
}

impl PackageRelease {
    /// Validates a GitHub `owner/name` and a release tag.
    ///
    /// # Errors
    /// Rejects a repository or tag outside the FR-084 grammar.
    #[implements("FR-084-AC-3")]
    pub fn try_new(repository: &str, tag: &str) -> Result<Self, CatalogError> {
        let component = |part: &str, limit: usize, punctuation: &[u8]| {
            (1..=limit).contains(&part.len())
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || punctuation.contains(&byte))
        };
        let valid = repository.split_once('/').is_some_and(|(owner, name)| {
            component(owner, 39, b"-") && component(name, 100, b"._-")
        }) && component(tag, 128, b"._+-");
        if !valid {
            return Err(index_invalid("invalid GitHub release of a package"));
        }
        Ok(Self {
            repository: repository.to_owned(),
            tag: tag.to_owned(),
        })
    }

    /// Returns the GitHub `owner/name`.
    #[must_use]
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// Returns the release tag.
    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }
}

impl TryFrom<PackageReleaseFields> for PackageRelease {
    type Error = CatalogError;

    fn try_from(fields: PackageReleaseFields) -> Result<Self, Self::Error> {
        Self::try_new(&fields.repository, &fields.tag)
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

impl ContributionKey {
    /// Reads a `<publisher>/<module>:<name>` selector for one contribution category.
    #[must_use]
    pub fn qualified(kind: ContributionKind, selector: &str) -> Option<(ModuleId, Self)> {
        let (module, name) = selector.split_once(':')?;
        let (publisher, module) = module.split_once('/')?;
        Some((
            ModuleId::try_new(publisher, module).ok()?,
            Self {
                kind,
                name: ContributionName::try_new(name).ok()?,
            },
        ))
    }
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
    /// Versions of `ix` that the module manifest admits, if the index states them.
    ///
    /// This only informs an operator. The manifest decides the admission.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub host: Option<VersionReq>,
    /// GitHub release that holds the packages. Without it they are beside the index.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub packages: Option<PackageRelease>,
    /// Artifacts available for exact platforms.
    pub artifacts: Vec<PlatformArtifact>,
    /// Direct module version and source requirements.
    pub dependencies: Vec<DependencyRequirement>,
    /// Named contributions and their membership.
    pub contributions: Vec<ContributionDeclaration>,
}

impl CatalogRelease {
    #[implements("FR-084-AC-1", "FR-084-AC-2", "FR-084-AC-3")]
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
        let asset = |artifact: &PlatformArtifact| {
            artifact
                .location
                .as_ref()
                .is_some_and(|location| !location.as_str().contains('/'))
        };
        if self.packages.is_some() && !self.artifacts.iter().all(asset) {
            return Err(index_invalid(
                "an artifact in a GitHub release requires the file name of its asset",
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
            || !declaration
                .members
                .iter()
                .all(|member| admits(declaration.key.kind, member))
        {
            return false;
        }
    }
    true
}

/// Whether a contribution of this kind may name the member.
fn admits(kind: ContributionKind, member: &ContributionRef) -> bool {
    let allowed = match kind {
        ContributionKind::Bundle => true,
        ContributionKind::Profile => {
            ContributionKind::from(member.kind) != ContributionKind::Profile
        }
        ContributionKind::Command | ContributionKind::Server | ContributionKind::Element => false,
    };
    allowed && ContributionName::try_new(&member.name).is_ok()
}

/// Whether canonically ordered declarations include the referenced contribution.
pub(crate) fn declares(declarations: &[ContributionDeclaration], member: &ContributionRef) -> bool {
    let wanted = (ContributionKind::from(member.kind), member.name.as_str());
    declarations
        .binary_search_by(|item| (item.key.kind, item.key.name.as_str()).cmp(&wanted))
        .is_ok()
}

pub(crate) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}
