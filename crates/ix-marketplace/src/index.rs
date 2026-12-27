// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared typed reader and writer for V1 IX catalog indexes (FR-072, FR-074).

use std::cmp::Ordering;
use std::io::{self, Write};
use std::path::Path;

use ix_trace_rs::implements;
use semver::Version;
use serde::{Deserialize, Deserializer, Serialize};

use crate::release::present;
use crate::storage::{open_regular, read_bounded};
use crate::{
    CatalogDeclarations, CatalogError, CatalogErrorCode, CatalogPublisher, CatalogRelease,
    CatalogSource, ModuleId, ModuleName, PublisherId, ReviewRecord, RootAssignment, SourceLocation,
    Withdrawal,
};

/// Name of the generated index alongside other publisher catalogs.
pub const INDEX_FILENAME: &str = "ix-index.json";
/// Maximum encoded catalog index size in bytes.
pub const MAX_INDEX_BYTES: usize = 1024 * 1024;
const SCHEMA_VERSION: u8 = 1;

/// Contribution categories advertised in catalog metadata.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContributionKind {
    /// An executable command contribution.
    Command,
    /// A deployable server contribution.
    Server,
    /// A pinned repository template contribution.
    Element,
    /// A profile contribution.
    Profile,
    /// A bundle contribution.
    Bundle,
}

impl From<ix_module::manifest::ContributionKind> for ContributionKind {
    fn from(kind: ix_module::manifest::ContributionKind) -> Self {
        use ix_module::manifest::ContributionKind as Contract;
        match kind {
            Contract::Command => Self::Command,
            Contract::Server => Self::Server,
            Contract::Element => Self::Element,
            Contract::Profile => Self::Profile,
        }
    }
}

/// Input entry for a module version and its advertised contribution kinds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogEntry {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    release: Option<CatalogRelease>,
    name: ModuleName,
    version: Version,
    contributions: Vec<ContributionKind>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    group: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    description: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    publisher: Option<PublisherId>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    review: Option<ReviewRecord>,
}

impl CatalogEntry {
    /// Creates a catalog entry. The enclosing index validates contribution membership.
    #[must_use]
    pub fn new(name: ModuleName, version: Version, contributions: Vec<ContributionKind>) -> Self {
        Self {
            release: None,
            name,
            version,
            contributions,
            group: None,
            description: None,
            publisher: None,
            review: None,
        }
    }

    /// Names the publisher of a module that is not the catalog's own.
    #[must_use]
    pub fn with_publisher(mut self, publisher: PublisherId) -> Self {
        self.publisher = Some(publisher);
        self
    }

    /// Returns the entry's publisher when it is not the catalog's own.
    #[must_use]
    pub fn publisher(&self) -> Option<&PublisherId> {
        self.publisher.as_ref()
    }

    /// Records who accepted this version.
    #[must_use]
    pub fn with_review(mut self, review: ReviewRecord) -> Self {
        self.review = Some(review);
        self
    }

    /// Drops the review record of a version whose release changes.
    #[must_use]
    pub fn without_review(mut self) -> Self {
        self.review = None;
        self
    }

    /// Returns the review record, if the catalog has one for this version.
    #[must_use]
    pub fn review(&self) -> Option<&ReviewRecord> {
        self.review.as_ref()
    }

    /// Attaches the group and description shared with the agent plugin catalogs.
    #[must_use]
    pub fn with_listing(mut self, group: String, description: String) -> Self {
        self.group = Some(group);
        self.description = Some(description);
        self
    }

    /// Returns the listing group, if the publisher supplied one.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// Returns the listing description, if the publisher supplied one.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Attaches release metadata for validation by the enclosing index.
    #[must_use]
    pub fn with_release(mut self, release: CatalogRelease) -> Self {
        self.release = Some(release);
        self
    }

    /// Returns the release metadata, if this entry advertises installable artifacts.
    #[must_use]
    pub fn release(&self) -> Option<&CatalogRelease> {
        self.release.as_ref()
    }

    /// Returns the unqualified module name.
    #[must_use]
    pub fn name(&self) -> &ModuleName {
        &self.name
    }

    /// Returns the full semantic version.
    #[must_use]
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// Returns the advertised contribution kinds.
    #[must_use]
    pub fn contributions(&self) -> &[ContributionKind] {
        &self.contributions
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CatalogDocument {
    schema_version: u8,
    publisher: PublisherId,
    entries: Vec<CatalogEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    publishers: Vec<CatalogPublisher>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    withdrawals: Vec<Withdrawal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assignments: Vec<RootAssignment>,
}

/// Validated catalog document used by discovery, snapshots and index generation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct CatalogIndex(CatalogDocument);

impl CatalogIndex {
    #[implements("FR-203-AC-1", "FR-203-AC-3", "FR-203-AC-4")]
    pub(crate) fn apply_withdrawals(&mut self, decisions: Vec<crate::Withdrawal>) {
        self.0.withdrawals = decisions;
    }

    #[implements("FR-203-AC-1", "FR-203-AC-4")]
    pub(crate) fn withdrawals(&self) -> &[crate::Withdrawal] {
        &self.0.withdrawals
    }

    /// Constructs and canonicalizes a V1 document for the supplied publisher.
    ///
    /// # Errors
    /// Returns `catalog_index_invalid` for duplicate entries or contribution kinds.
    pub fn try_new(
        publisher: PublisherId,
        entries: Vec<CatalogEntry>,
    ) -> Result<Self, CatalogError> {
        Self::try_with_declarations(publisher, entries, CatalogDeclarations::default())
    }

    /// Constructs and canonicalizes a V1 document with its declarations.
    ///
    /// # Errors
    /// Returns `catalog_index_invalid` for inconsistent entries or declarations.
    pub fn try_with_declarations(
        publisher: PublisherId,
        entries: Vec<CatalogEntry>,
        declarations: CatalogDeclarations,
    ) -> Result<Self, CatalogError> {
        let CatalogDeclarations {
            publishers,
            withdrawals,
            assignments,
        } = declarations;
        Self::validate(CatalogDocument {
            schema_version: SCHEMA_VERSION,
            publisher,
            entries,
            publishers,
            withdrawals,
            assignments,
        })
    }

    /// Decodes an index and validates its complete wire shape.
    ///
    /// # Errors
    /// Returns `catalog_index_too_large` above the byte limit or `catalog_index_invalid`
    /// for malformed, unsupported or inconsistent metadata.
    #[implements("FR-072-AC-2")]
    pub fn decode(bytes: &[u8]) -> Result<Self, CatalogError> {
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(index_too_large());
        }
        serde_json::from_slice(bytes).map_err(|error| {
            let location = format!("line {} column {}", error.line(), error.column());
            index_invalid("invalid marketplace index").with_context("location", location)
        })
    }

    /// Reads and validates a bounded index from a local regular file.
    ///
    /// # Errors
    /// Returns a catalog read or validation error if the file is unavailable or invalid.
    #[implements("FR-074-AC-3")]
    pub fn read_file(path: &Path) -> Result<Self, CatalogError> {
        let file = open_regular(path).map_err(|error| {
            CatalogError::new(
                CatalogErrorCode::FetchFailed,
                "could not open local catalog",
            )
            .with_context("io", error.kind().to_string())
        })?;
        Self::decode(&read_bounded(file, MAX_INDEX_BYTES)?)
    }

    /// Returns the publisher asserted by the index.
    #[must_use]
    pub fn publisher(&self) -> &PublisherId {
        &self.0.publisher
    }

    /// Returns the canonically sorted versions advertised by the index.
    #[must_use]
    pub fn entries(&self) -> &[CatalogEntry] {
        &self.0.entries
    }

    /// Pairs each entry with its qualified publisher, including implicit catalog ownership.
    #[implements("FR-072-AC-7", "FR-202-AC-2")]
    pub fn published_entries(&self) -> impl Iterator<Item = (&PublisherId, &CatalogEntry)> {
        self.entries()
            .iter()
            .map(|entry| (entry.publisher().unwrap_or(self.publisher()), entry))
    }

    pub(crate) fn assignments(&self) -> &[RootAssignment] {
        &self.0.assignments
    }

    /// Returns the publishers, withdrawals and root assignments of the index.
    #[must_use]
    pub fn declarations(&self) -> CatalogDeclarations {
        CatalogDeclarations {
            publishers: self.0.publishers.clone(),
            withdrawals: self.0.withdrawals.clone(),
            assignments: self.0.assignments.clone(),
        }
    }

    /// Checks that the registration of `source` permits what the index asserts.
    ///
    /// # Errors
    /// Returns `catalog_publisher_mismatch` for another catalog publisher and
    /// `catalog_index_invalid` for a declaration that this kind of source cannot make.
    #[implements("FR-072-AC-1", "FR-072-AC-7", "FR-202-AC-2")]
    pub fn permitted_by(&self, source: &CatalogSource) -> Result<(), CatalogError> {
        self.check_source(source, false)
    }

    #[implements("FR-200-AC-5")]
    pub(crate) fn check_source(
        &self,
        source: &CatalogSource,
        trusted: bool,
    ) -> Result<(), CatalogError> {
        if self.publisher() != source.publisher() {
            return Err(CatalogError::new(
                CatalogErrorCode::PublisherMismatch,
                "publisher does not match the registered catalog source",
            )
            .with_context("publisher", self.publisher().as_str())
            .with_context("expected_publisher", source.publisher().as_str()));
        }
        let (publishers, assignments) = match source.location() {
            SourceLocation::Official { .. } => (true, false),
            SourceLocation::Private { .. } => (false, trusted),
            SourceLocation::Https { .. }
            | SourceLocation::Git { .. }
            | SourceLocation::Local { .. } => (false, false),
        };
        if (!publishers && !self.0.publishers.is_empty())
            || (!assignments && !self.0.assignments.is_empty())
        {
            return Err(index_invalid(
                "the catalog source cannot list other publishers or assign command roots",
            ));
        }
        Ok(())
    }

    #[implements(
        "FR-072-AC-2",
        "FR-072-AC-7",
        "FR-202-AC-2",
        "FR-074-AC-1",
        "FR-084-AC-1",
        "FR-084-AC-2",
        "FR-084-AC-3"
    )]
    fn validate(mut document: CatalogDocument) -> Result<Self, CatalogError> {
        if document.schema_version != SCHEMA_VERSION {
            return Err(index_invalid(
                "unsupported marketplace index schema version",
            ));
        }
        let mut declarations = CatalogDeclarations {
            publishers: std::mem::take(&mut document.publishers),
            withdrawals: std::mem::take(&mut document.withdrawals),
            assignments: std::mem::take(&mut document.assignments),
        };
        declarations.canonicalize(&document.publisher)?;
        for declaration in &declarations.publishers {
            ix_module::publisher::check_claim(declaration.name.as_str(), [])
                .map_err(|_| index_invalid("invalid community publisher claim"))?;
        }
        for entry in &mut document.entries {
            if entry.publisher.as_ref().is_some_and(|publisher| {
                *publisher == document.publisher
                    || !declarations.lists(&document.publisher, publisher.as_str())
            }) {
                return Err(index_invalid(
                    "the publisher of an entry is not a listed publisher",
                ));
            }
            if let Some(review) = &entry.review {
                review.validate()?;
            }
            entry.contributions.sort_unstable();
            if entry.contributions.is_empty()
                || entry
                    .contributions
                    .windows(2)
                    .any(|pair| matches!(pair, [left, right] if left == right))
            {
                return Err(index_invalid(
                    "index entries require distinct contribution kinds",
                ));
            }
            if let Some(release) = &mut entry.release {
                let publisher = entry.publisher.as_ref().unwrap_or(&document.publisher);
                if ModuleId::try_new(publisher.as_str(), entry.name.as_str()).is_err() {
                    return Err(index_invalid(
                        "release exceeds the module storage namespace limit",
                    ));
                }
                release.validate(&entry.contributions)?;
                if let (Some(packages), Some(publisher)) = (&release.packages, &entry.publisher)
                    && !declarations.publishers.iter().any(|listed| {
                        listed.name == *publisher
                            && listed.github_repository().is_some_and(|repository| {
                                repository.eq_ignore_ascii_case(packages.repository())
                            })
                    })
                {
                    return Err(index_invalid(
                        "the packages are not in the repository of their publisher",
                    ));
                }
            }
        }
        document.entries.sort_unstable_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.publisher.cmp(&right.publisher))
                .then_with(|| newest_first(&left.version, &right.version))
        });
        if document.entries.windows(2).any(|pair| {
            matches!(pair, [left, right] if left.name == right.name
                && left.publisher == right.publisher
                && left.version == right.version)
        }) {
            return Err(index_invalid("index has duplicate module versions"));
        }
        let unlisted = |module: &ModuleId| {
            document.publisher.as_str() != module.publisher()
                || !document
                    .entries
                    .iter()
                    .any(|entry| entry.publisher.is_none() && entry.name.as_str() == module.name())
        };
        if declarations
            .assignments
            .iter()
            .any(|assignment| unlisted(&assignment.module))
        {
            return Err(index_invalid(
                "a root assignment names a module that the index does not list",
            ));
        }
        document.publishers = declarations.publishers;
        document.withdrawals = declarations.withdrawals;
        document.assignments = declarations.assignments;
        Ok(Self(document))
    }
}

impl<'de> Deserialize<'de> for CatalogIndex {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let document = CatalogDocument::deserialize(deserializer)?;
        Self::validate(document).map_err(serde::de::Error::custom)
    }
}

pub(crate) fn newest_first(left: &Version, right: &Version) -> Ordering {
    right
        .cmp_precedence(left)
        // BuildMetadata orders numeric identifiers by value and breaks equal-value ties by width.
        .then_with(|| left.build.cmp(&right.build))
}

pub(crate) fn index_invalid(message: &str) -> CatalogError {
    CatalogError::new(CatalogErrorCode::IndexInvalid, message)
}

pub(crate) fn index_too_large() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::IndexTooLarge,
        "marketplace index exceeds its byte limit",
    )
}

pub(crate) fn encode<T: Serialize>(value: &T, limit: usize) -> Result<Vec<u8>, CatalogError> {
    let mut encoded = BoundedBytes {
        bytes: Vec::new(),
        limit,
    };
    let result = serde_json::to_writer(&mut encoded, value).map_err(io::Error::from);
    match result {
        Ok(()) => Ok(encoded.bytes),
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => Err(index_too_large()),
        Err(_) => Err(index_invalid("could not encode marketplace index")),
    }
}

struct BoundedBytes {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
