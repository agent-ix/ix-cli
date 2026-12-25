// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Elements supplied by taps, and the discovery cache shared with npm IX (FR-145).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ix_marketplace::SearchMode;
use ix_module::manifest::ElementContribution;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::files;
use crate::tap::github_name;
use crate::{ElementError, ElementErrorCode, ElementTap};

const FRESH: Duration = Duration::from_hours(1);
const TEMPLATE_SUFFIX: &str = "-cookiecutter";

/// One repository reported by GitHub.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepositoryListing {
    /// Repository name without its owner.
    pub name: String,
    /// Repository description, or empty text.
    pub description: String,
}

/// Source of the element repositories of one organization.
pub trait ElementDiscovery {
    /// Returns every repository of `owner` that has the element topic.
    ///
    /// # Errors
    /// Returns `element_discovery_failed` unless the result is complete.
    fn repositories(&self, owner: &str) -> Result<Vec<RepositoryListing>, ElementError>;
}

/// An element supplied by one tap, in the npm cache record shape.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ElementEntry {
    #[serde(rename = "type")]
    element_type: String,
    name: String,
    description: String,
    repo_url: String,
    tap: String,
}

impl ElementEntry {
    /// Derives the element that `tap` supplies for one of its repositories.
    ///
    /// # Errors
    /// Returns `element_discovery_failed` when the tap cannot supply that repository.
    pub fn try_new(tap: &ElementTap, repository: RepositoryListing) -> Result<Self, ElementError> {
        let RepositoryListing { name, description } = repository;
        if !github_name(&name) || tap.repository().is_some_and(|only| only != name) {
            return Err(ElementError::new(
                ElementErrorCode::DiscoveryFailed,
                format!("Tap '{tap}' reported an invalid repository name."),
            )
            .with_context("tap", tap.to_string()));
        }
        Ok(Self {
            element_type: name
                .strip_suffix(TEMPLATE_SUFFIX)
                .unwrap_or(&name)
                .to_owned(),
            repo_url: format!("https://github.com/{}/{name}", tap.owner()),
            tap: tap.to_string(),
            name,
            description,
        })
    }

    /// Returns the type accepted by `ix elements init`.
    #[must_use]
    pub fn element_type(&self) -> &str {
        &self.element_type
    }

    /// Returns the repository name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the description, or empty text.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the HTTPS repository URL.
    #[must_use]
    pub fn repository(&self) -> &str {
        &self.repo_url
    }

    /// Pins this element's repository to one commit under the shared module contract.
    #[must_use]
    pub fn pinned(&self, revision: String) -> ElementContribution {
        ElementContribution {
            name: self.element_type.clone(),
            repository: self.repo_url.clone(),
            revision,
            directory: None,
        }
    }

    /// Reports whether a stored entry is one that `tap` would derive itself.
    fn supplied_by(&self, tap: &ElementTap) -> bool {
        let listing = RepositoryListing {
            name: self.name.clone(),
            description: self.description.clone(),
        };
        // npm stores GitHub's own spelling of the owner in the URL.
        Self::try_new(tap, listing).is_ok_and(|derived| {
            derived.element_type == self.element_type
                && derived.tap == self.tap
                && derived.repo_url.eq_ignore_ascii_case(&self.repo_url)
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CacheRecord {
    /// Unix epoch milliseconds.
    cached_at: u64,
    elements: Vec<ElementEntry>,
}

/// Per-tap discovery records at the npm paths.
#[derive(Clone, Debug)]
pub struct ElementCache {
    directory: PathBuf,
}

impl ElementCache {
    /// Selects the IX cache root without reading or creating it.
    #[must_use]
    pub fn new(cache_root: &Path) -> Self {
        Self {
            directory: cache_root.join("elements"),
        }
    }

    /// Removes the record of one tap.
    ///
    /// # Errors
    /// Returns a storage error when an existing record cannot be removed.
    #[implements("FR-144-AC-2")]
    pub fn invalidate(&self, tap: &str) -> Result<(), ElementError> {
        let path = self.path(tap);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(ElementError::storage("remove", &path, &error))
            }
            _ => Ok(()),
        }
    }

    /// Returns the record of `tap`, or `None` when no usable record exists.
    #[implements("FR-145-AC-3")]
    fn read(&self, tap: &ElementTap) -> Option<CacheRecord> {
        let bytes = files::read(&self.path(&tap.to_string())).ok()??;
        let record: CacheRecord = serde_json::from_slice(&bytes).ok()?;
        // Different taps can share one npm file name.
        record
            .elements
            .iter()
            .all(|entry| entry.supplied_by(tap))
            .then_some(record)
    }

    fn write(&self, tap: &ElementTap, record: &CacheRecord) -> Result<(), ElementError> {
        let path = self.path(&tap.to_string());
        let failed = |error| ElementError::storage("write", &path, &error);
        let bytes = serde_json::to_vec_pretty(record).map_err(|error| failed(error.into()))?;
        fs::create_dir_all(&self.directory).map_err(failed)?;
        files::replace(&path, &bytes).map_err(failed)
    }

    fn path(&self, tap: &str) -> PathBuf {
        let slug: String = tap
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || character == '-' {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        self.directory.join(format!("{slug}.json"))
    }
}

/// Cache-first discovery over configured taps.
pub struct TapElements<'a> {
    cache: &'a ElementCache,
    discovery: &'a dyn ElementDiscovery,
    mode: SearchMode,
    now: Duration,
}

impl<'a> TapElements<'a> {
    /// Binds discovery to one fetch policy and one time since the Unix epoch.
    #[must_use]
    pub fn new(
        cache: &'a ElementCache,
        discovery: &'a dyn ElementDiscovery,
        mode: SearchMode,
        now: Duration,
    ) -> Self {
        Self {
            cache,
            discovery,
            mode,
            now,
        }
    }

    /// Returns the elements of one tap in source order.
    ///
    /// # Errors
    /// Returns a discovery, missing-cache or storage error.
    #[implements("FR-145-AC-1", "FR-145-AC-2", "FR-145-AC-3")]
    pub fn list(&self, tap: &ElementTap) -> Result<Vec<ElementEntry>, ElementError> {
        if let Some(name) = tap.repository() {
            let listing = RepositoryListing {
                name: name.to_owned(),
                description: String::new(),
            };
            return Ok(vec![ElementEntry::try_new(tap, listing)?]);
        }
        let now = u64::try_from(self.now.as_millis()).unwrap_or(u64::MAX);
        let cached = match self.mode {
            SearchMode::Refresh => None,
            SearchMode::Offline => {
                return self
                    .cache
                    .read(tap)
                    .map(|record| record.elements)
                    .ok_or_else(|| {
                        ElementError::new(
                            ElementErrorCode::OfflineMissing,
                            format!("Tap '{tap}' has no cached element list."),
                        )
                        .with_context("tap", tap.to_string())
                    });
            }
            SearchMode::CacheFirst => self.cache.read(tap).filter(|record| {
                Duration::from_millis(now.saturating_sub(record.cached_at)) <= FRESH
            }),
        };
        if let Some(record) = cached {
            return Ok(record.elements);
        }
        let elements = self
            .discovery
            .repositories(tap.owner())?
            .into_iter()
            .map(|repository| ElementEntry::try_new(tap, repository))
            .collect::<Result<Vec<_>, _>>()?;
        let record = CacheRecord {
            cached_at: now,
            elements,
        };
        self.cache.write(tap, &record)?;
        Ok(record.elements)
    }

    /// Returns the first element of `element_type` in tap order.
    ///
    /// # Errors
    /// Returns `element_unknown` when no tap supplies the type. A tap that cannot be
    /// read stops the search, so a later tap never replaces it.
    #[implements("FR-146-AC-2")]
    pub fn find(
        &self,
        taps: &[ElementTap],
        element_type: &str,
    ) -> Result<ElementEntry, ElementError> {
        for tap in taps {
            let found = self
                .list(tap)?
                .into_iter()
                .find(|entry| entry.element_type == element_type);
            if let Some(entry) = found {
                return Ok(entry);
            }
        }
        Err(ElementError::new(
            ElementErrorCode::ElementUnknown,
            format!("Unknown element type '{element_type}'."),
        ))
    }
}
