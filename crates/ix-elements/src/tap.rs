// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Element taps in the file shared with npm IX (FR-144).

use std::fmt;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ix_trace_rs::implements;
use yaml_serde::{Mapping, Value};

use crate::files;
use crate::{ElementError, ElementErrorCode};

/// The tap that is always configured.
pub const ROOT_TAP: &str = "github.com/agent-ix";

const TAP_FILE: &str = "elements-taps.yaml";
const LOCK_FILE: &str = "elements-taps.lock";
const TAPS_KEY: &str = "taps";

/// A GitHub organization or a single GitHub repository.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElementTap {
    owner: String,
    repository: Option<String>,
}

impl ElementTap {
    /// Returns the GitHub owner.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Returns the repository of a single-repository tap.
    #[must_use]
    pub fn repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }
}

impl FromStr for ElementTap {
    type Err = ElementError;

    #[implements("FR-144-AC-3")]
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            ElementError::new(
                ElementErrorCode::TapInvalid,
                format!(
                    "Invalid tap '{value}'. Expected 'github.com/<org>' or 'github.com/<org>/<repo>'."
                ),
            )
            .with_context("tap", value)
        };
        let path = value.strip_prefix("github.com/").ok_or_else(invalid)?;
        let (owner, repository) = match path.split_once('/') {
            Some((owner, repository)) => (owner, Some(repository)),
            None => (path, None),
        };
        if !github_name(owner) || repository.is_some_and(|name| !github_name(name)) {
            return Err(invalid());
        }
        Ok(Self {
            owner: owner.to_owned(),
            repository: repository.map(str::to_owned),
        })
    }
}

impl fmt::Display for ElementTap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "github.com/{}", self.owner)?;
        self.repository
            .as_ref()
            .map_or(Ok(()), |repository| write!(formatter, "/{repository}"))
    }
}

/// Accepts one GitHub path component that cannot traverse a URL or directory.
pub(crate) fn github_name(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

/// The operator's tap list below one selected configuration root.
#[derive(Clone, Debug)]
pub struct TapStore {
    directory: PathBuf,
}

impl TapStore {
    /// Selects a configuration root without reading or creating it.
    #[must_use]
    pub fn new(user_root: &Path) -> Self {
        Self {
            directory: user_root.to_owned(),
        }
    }

    /// Returns the configured tap text in order, with the root tap included.
    ///
    /// Entries written by hand can be invalid. [`Self::sources`] refuses them.
    ///
    /// # Errors
    /// Returns `element_taps_invalid` when the file is not a tap list.
    #[implements("FR-144-AC-1", "FR-144-AC-4")]
    pub fn list(&self) -> Result<Vec<String>, ElementError> {
        self.read().map(|document| document.taps)
    }

    /// Returns every tap as a typed repository source.
    ///
    /// # Errors
    /// Returns `element_tap_invalid` for an entry that is not a supported tap.
    #[implements("FR-144-AC-4")]
    pub fn sources(&self) -> Result<Vec<ElementTap>, ElementError> {
        self.list()?.iter().map(|tap| tap.parse()).collect()
    }

    /// Adds a tap and reports whether the file changed.
    ///
    /// # Errors
    /// Returns a tap file or storage error. The previous file stays in place.
    #[implements("FR-144-AC-2", "FR-144-AC-5")]
    pub fn add(&self, tap: &ElementTap) -> Result<bool, ElementError> {
        let tap = tap.to_string();
        if self.list()?.contains(&tap) {
            return Ok(false);
        }
        self.update(|taps| {
            if taps.contains(&tap) {
                return false;
            }
            taps.push(tap);
            true
        })
    }

    /// Removes a tap by its configured text and reports whether the file changed.
    ///
    /// # Errors
    /// Returns `element_tap_protected` for the root tap, or a tap file or storage error.
    #[implements("FR-144-AC-3", "FR-144-AC-4", "FR-144-AC-6")]
    pub fn remove(&self, tap: &str) -> Result<bool, ElementError> {
        if tap == ROOT_TAP {
            return Err(ElementError::new(
                ElementErrorCode::TapProtected,
                format!("Cannot remove the root tap '{ROOT_TAP}'."),
            )
            .with_context("tap", tap));
        }
        if !self.list()?.iter().any(|entry| entry == tap) {
            return Ok(false);
        }
        self.update(|taps| {
            let configured = taps.len();
            taps.retain(|entry| entry != tap);
            taps.len() != configured
        })
    }

    fn update(&self, edit: impl FnOnce(&mut Vec<String>) -> bool) -> Result<bool, ElementError> {
        fs::create_dir_all(&self.directory)
            .map_err(|error| ElementError::storage("create", &self.directory, &error))?;
        let _lock = self.lock()?;
        let mut document = self.read()?;
        if !edit(&mut document.taps) {
            return Ok(false);
        }
        document.other.insert(
            TAPS_KEY.into(),
            Value::Sequence(document.taps.into_iter().map(Value::String).collect()),
        );
        let path = self.path();
        let yaml = yaml_serde::to_string(&document.other).map_err(|_| self.invalid())?;
        files::replace(&path, yaml.as_bytes())
            .map_err(|error| ElementError::storage("replace", &path, &error))?;
        Ok(true)
    }

    fn lock(&self) -> Result<File, ElementError> {
        let path = self.directory.join(LOCK_FILE);
        files::lock(&path).map_err(|error| ElementError::storage("lock", &path, &error))
    }

    fn read(&self) -> Result<Document, ElementError> {
        let bytes = files::read(&self.path())
            .map_err(|error| self.invalid().with_context("io", error.kind().to_string()))?
            .unwrap_or_default();
        let other = yaml_serde::from_slice::<Option<Mapping>>(&bytes)
            .map_err(|_| self.invalid())?
            .unwrap_or_default();
        let mut taps = Vec::new();
        match other.get(TAPS_KEY) {
            None | Some(Value::Null) => {}
            Some(Value::Sequence(entries)) => {
                for entry in entries {
                    let tap = entry.as_str().ok_or_else(|| self.invalid())?;
                    if !taps.iter().any(|known| known == tap) {
                        taps.push(tap.to_owned());
                    }
                }
            }
            Some(_) => return Err(self.invalid()),
        }
        if !taps.iter().any(|tap| tap == ROOT_TAP) {
            taps.insert(0, ROOT_TAP.to_owned());
        }
        Ok(Document { taps, other })
    }

    fn path(&self) -> PathBuf {
        self.directory.join(TAP_FILE)
    }

    fn invalid(&self) -> ElementError {
        let path = self.path();
        ElementError::new(
            ElementErrorCode::TapsInvalid,
            format!("{} is not a list of element taps.", path.display()),
        )
        .with_context("path", path.display().to_string())
    }
}

/// The complete tap document. `other` keeps keys that belong to another writer.
struct Document {
    taps: Vec<String>,
    other: Mapping,
}
