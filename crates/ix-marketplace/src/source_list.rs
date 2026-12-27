// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Projection of the shared plugin and module source list onto the catalog index (FR-186).
//!
//! The list also feeds the agent plugin catalogs, so their keys are ignored here.

use std::path::Path;

use ix_trace_rs::implements;
use semver::Version;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::index::{index_invalid, index_too_large};
use crate::release::present;
use crate::storage::{open_regular, read_bounded};
use crate::{
    CatalogDeclarations, CatalogEntry, CatalogError, CatalogErrorCode, CatalogIndex,
    CatalogPublisher, CatalogRelease, MAX_INDEX_BYTES, ModuleName, PackageRelease, PublisherId,
    ReviewRecord, Withdrawal,
};

#[derive(Deserialize)]
struct SourceList {
    plugins: Vec<SourceEntry>,
    /// Modules that are not agent plugins, such as bundles.
    #[serde(default)]
    modules: Vec<SourceEntry>,
    /// Publishers other than the catalog's own.
    #[serde(default)]
    publishers: Vec<CatalogPublisher>,
    #[serde(default)]
    withdrawals: Vec<Withdrawal>,
    /// Read only to refuse it, because other unknown keys are ignored.
    #[serde(default, deserialize_with = "present")]
    assignments: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct SourceEntry {
    group: String,
    description: String,
    /// Source repository, which also releases the packages unless `packages` says otherwise.
    #[serde(default)]
    repo: Option<String>,
    #[serde(default, deserialize_with = "present")]
    packages: Option<PackageRelease>,
    #[serde(default)]
    ix: Option<IxModule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IxModule {
    module: ModuleName,
    /// Publisher of a module that is not the catalog's own.
    #[serde(default)]
    publisher: Option<PublisherId>,
    #[serde(default)]
    published: Option<Published>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Published {
    version: Version,
    release: CatalogRelease,
    #[serde(default)]
    review: Option<ReviewRecord>,
}

/// Names the GitHub release that holds the packages of one published entry.
#[implements("FR-186-AC-7")]
fn package_release(
    catalog: &PublisherId,
    publishers: &[CatalogPublisher],
    publisher: Option<&PublisherId>,
    repo: Option<&str>,
    packages: Option<PackageRelease>,
    version: &Version,
) -> Result<PackageRelease, CatalogError> {
    let tag = format!("v{version}");
    if let Some(publisher) = publisher {
        if packages.is_some() {
            return Err(index_invalid(
                "an entry of another publisher cannot name its packages",
            ));
        }
        let repository = publishers
            .iter()
            .find(|listed| listed.name == *publisher)
            .and_then(CatalogPublisher::github_repository)
            .ok_or_else(|| index_invalid("the publisher has no listed GitHub repository"))?;
        return PackageRelease::try_new(repository, &tag);
    }
    let release = match (packages, repo) {
        (Some(packages), _) => packages,
        (None, Some(repo)) => PackageRelease::try_new(repo, &tag)?,
        (None, None) => {
            return Err(index_invalid("a published entry names no repository"));
        }
    };
    let owned = release
        .repository()
        .split_once('/')
        .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(catalog.as_str()));
    if !owned {
        return Err(index_invalid(
            "the packages of a catalog's own entry must be in its GitHub account",
        ));
    }
    Ok(release)
}

impl CatalogIndex {
    /// Builds a publisher's index from the published entries of its source list.
    ///
    /// # Errors
    /// Returns `catalog_index_too_large` or `catalog_index_invalid` for the list or its projection.
    #[implements("FR-186-AC-2", "FR-186-AC-5", "FR-186-AC-7")]
    pub fn from_source_list(catalog: PublisherId, bytes: &[u8]) -> Result<Self, CatalogError> {
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(index_too_large());
        }
        let list: SourceList = serde_json::from_slice(bytes).map_err(|error| {
            let location = format!("line {} column {}", error.line(), error.column());
            index_invalid("invalid marketplace source list").with_context("location", location)
        })?;
        if list.assignments.is_some() {
            return Err(index_invalid("a source list cannot assign command roots"));
        }
        let entries = list
            .plugins
            .into_iter()
            .chain(list.modules)
            .filter_map(|entry| {
                let IxModule {
                    module,
                    publisher,
                    published,
                } = entry.ix?;
                let Published {
                    version,
                    mut release,
                    review,
                } = published?;
                if release.packages.is_some() {
                    return Some(Err(index_invalid(
                        "a source list names the packages beside the module, not in its release",
                    )));
                }
                match package_release(
                    &catalog,
                    &list.publishers,
                    publisher.as_ref(),
                    entry.repo.as_deref(),
                    entry.packages,
                    &version,
                ) {
                    Ok(packages) => release.packages = Some(packages),
                    Err(error) => return Some(Err(error)),
                }
                let mut kinds: Vec<_> = release
                    .contributions
                    .iter()
                    .map(|declaration| declaration.key.kind)
                    .collect();
                kinds.sort_unstable();
                kinds.dedup();
                let mut listed = CatalogEntry::new(module, version, kinds)
                    .with_listing(entry.group, entry.description)
                    .with_release(release);
                if let Some(publisher) = publisher {
                    listed = listed.with_publisher(publisher);
                }
                if let Some(review) = review {
                    listed = listed.with_review(review);
                }
                Some(Ok(listed))
            })
            .collect::<Result<_, _>>()?;
        let declarations = CatalogDeclarations {
            publishers: list.publishers,
            withdrawals: list.withdrawals,
            assignments: Vec::new(),
        };
        Self::try_with_declarations(catalog, entries, declarations)
    }

    /// Reads a bounded source list from a local regular file and projects it.
    ///
    /// # Errors
    /// Returns a catalog read or validation error.
    pub fn read_source_list(publisher: PublisherId, path: &Path) -> Result<Self, CatalogError> {
        let file = open_regular(path).map_err(|error| {
            CatalogError::new(
                CatalogErrorCode::FetchFailed,
                "could not open the source list",
            )
            .with_context("io", error.kind().to_string())
        })?;
        Self::from_source_list(publisher, &read_bounded(file, MAX_INDEX_BYTES)?)
    }
}
