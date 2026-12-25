// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Validated project names and scaffold requests (FR-147).

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use ix_trace_rs::implements;

use crate::{ElementError, ElementErrorCode};

/// A project name accepted by templates, with its npm directory slug.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectName {
    text: String,
    slug: String,
}

impl ProjectName {
    /// Returns the name passed to the template.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Returns the lowercase directory name that npm IX derives.
    #[must_use]
    pub fn slug(&self) -> &str {
        &self.slug
    }
}

impl FromStr for ProjectName {
    type Err = ElementError;

    #[implements("FR-147-AC-2")]
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let slug = slug(name);
        if slug.is_empty()
            // Cookiecutter evaluates the name as a Jinja template.
            || name.contains(['/', '\\', '{', '}'])
            || name.contains("..")
            || name.chars().any(char::is_control)
        {
            return Err(ElementError::new(
                ElementErrorCode::NameInvalid,
                "A project name needs an ASCII letter or digit and cannot contain a path separator, '..', a brace or a control character.",
            ));
        }
        Ok(Self {
            text: name.to_owned(),
            slug,
        })
    }
}

/// Joins runs of lowercase letters and digits with single hyphens. Other characters
/// are dropped, except that whitespace, `_` and `-` separate runs.
fn slug(name: &str) -> String {
    let mut slug = String::new();
    let mut separated = false;
    for character in name.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            if separated && !slug.is_empty() {
                slug.push('-');
            }
            separated = false;
            slug.push(character);
        } else if character.is_whitespace() || matches!(character, '_' | '-') {
            separated = true;
        }
    }
    slug
}

/// A GitHub organization that owns the new repository.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Organization(String);

impl Organization {
    /// Returns the organization name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Organization {
    type Err = ElementError;

    #[implements("FR-147-AC-2")]
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        if name.is_empty()
            || name.starts_with('-')
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(ElementError::new(
                ElementErrorCode::NameInvalid,
                "A GitHub organization uses ASCII letters, digits and '-', and cannot start with '-'.",
            ));
        }
        Ok(Self(name.to_owned()))
    }
}

impl fmt::Display for Organization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// How far a published project is taken into version control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepositorySteps {
    /// Leave the project outside Git.
    None,
    /// Commit the project locally.
    Commit,
    /// Commit the project and create its private GitHub repository.
    Remote,
}

/// One accepted request for a new repository.
#[derive(Clone, Debug)]
pub struct Project {
    /// Name passed to the template.
    pub name: ProjectName,
    /// Owner passed to the template and to GitHub.
    pub organization: Organization,
    /// Directory that receives the project directory.
    pub output: PathBuf,
    /// Version control steps after publication.
    pub steps: RepositorySteps,
}
