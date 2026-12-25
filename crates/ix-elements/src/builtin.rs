// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Repositories rendered from files built into IX (FR-148).

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::str::FromStr;

use ix_module::manifest::{HOST_RESERVED_ROOTS, ModuleManifest};
use ix_trace_rs::implements;

use crate::{ElementError, ElementErrorCode, Organization, ProjectName};

/// Element type of the built-in module repository.
pub const IX_MODULE: &str = "ix-module";
/// Listing text of the built-in module repository.
pub const IX_MODULE_DESCRIPTION: &str = "Rust repository for one IX module";
/// GitHub topic that lets an organization tap discover a repository.
pub const ELEMENT_TOPIC: &str = "ix-element";

/// One rendered repository that has not been written.
#[derive(Clone, Debug)]
pub struct BuiltinRepository {
    kind: Kind,
    directory: String,
    files: Vec<(&'static str, String)>,
}

#[derive(Clone, Debug)]
enum Kind {
    Module,
    Element(ElementType),
}

impl BuiltinRepository {
    /// Returns the repository and directory name.
    #[must_use]
    pub fn directory(&self) -> &str {
        &self.directory
    }

    pub(crate) fn template(&self) -> &'static str {
        match self.kind {
            Kind::Module => IX_MODULE,
            Kind::Element(_) => "element",
        }
    }

    pub(crate) fn element_type(&self) -> &str {
        match &self.kind {
            Kind::Module => IX_MODULE,
            Kind::Element(element) => element.as_str(),
        }
    }

    pub(crate) const fn is_element(&self) -> bool {
        matches!(self.kind, Kind::Element(_))
    }

    /// Writes the repository directory below an existing parent.
    pub(crate) fn write(&self, parent: &Path) -> io::Result<()> {
        let root = parent.join(&self.directory);
        fs::create_dir(&root)?;
        for (path, content) in &self.files {
            let path = root.join(path);
            if let Some(directory) = path.parent() {
                fs::create_dir_all(directory)?;
            }
            fs::write(path, content)?;
        }
        Ok(())
    }
}

/// Renders a Rust repository for the module `<org>/<slug>`.
///
/// `host` is the running IX version. `reserved` holds the running host's command roots in addition to those reserved by
/// the module contract.
///
/// # Errors
/// Returns `element_name_invalid` for an invalid module identity or a reserved root.
#[implements("FR-148-AC-1", "FR-148-AC-2")]
pub fn module_repository(
    name: &ProjectName,
    organization: &Organization,
    host: &str,
    reserved: &BTreeSet<String>,
) -> Result<BuiltinRepository, ElementError> {
    let slug = name.slug();
    if HOST_RESERVED_ROOTS.contains(&slug) || reserved.contains(slug) {
        return Err(ElementError::new(
            ElementErrorCode::NameInvalid,
            format!("IX reserves the command '{slug}'. Choose another module name."),
        ));
    }
    let manifest = format!(
        include_str!("../templates/ix-module/ix-module.toml"),
        organization = organization,
        slug = slug,
        host = host,
    );
    let identity = ix_module::manifest::ModuleId::try_new(organization.as_str(), slug);
    if identity.is_err() || ModuleManifest::parse(&manifest).is_err() {
        return Err(ElementError::new(
            ElementErrorCode::NameInvalid,
            format!("'{organization}/{slug}' is not a valid module ID."),
        ));
    }
    Ok(BuiltinRepository {
        kind: Kind::Module,
        directory: slug.to_owned(),
        files: vec![
            (
                ".gitignore",
                include_str!("../templates/ix-module/gitignore").to_owned(),
            ),
            (
                "Cargo.toml",
                format!(
                    include_str!("../templates/ix-module/Cargo.toml.txt"),
                    slug = slug
                ),
            ),
            (
                "README.md",
                format!(
                    include_str!("../templates/ix-module/README.md"),
                    organization = organization,
                    slug = slug,
                ),
            ),
            (
                "src/main.rs",
                format!(
                    include_str!("../templates/ix-module/main.rs.txt"),
                    slug = slug
                ),
            ),
            ("module/ix-module.toml", manifest),
        ],
    })
}

/// An element type that is also its own repository slug.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElementType(String);

impl ElementType {
    /// Returns the type accepted by `ix elements init`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ElementType {
    type Err = ElementError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let name = value.strip_suffix("-cookiecutter").unwrap_or(value);
        let slug: ProjectName = name.parse()?;
        if slug.slug() != name || !name.starts_with(|first: char| first.is_ascii_lowercase()) {
            return Err(ElementError::new(
                ElementErrorCode::NameInvalid,
                "An element name uses lowercase letters, digits and single hyphens, and starts with a letter.",
            ));
        }
        Ok(Self(name.to_owned()))
    }
}

/// Renders a cookiecutter template repository for a new element.
#[must_use]
#[implements("FR-148-AC-3")]
pub fn element_repository(element: &ElementType, organization: &Organization) -> BuiltinRepository {
    let name = element.as_str();
    BuiltinRepository {
        directory: format!("{name}-cookiecutter"),
        files: vec![
            (
                "README.md",
                format!(
                    include_str!("../templates/element/README.md"),
                    organization = organization,
                    name = name,
                ),
            ),
            (
                "cookiecutter.json",
                format!(
                    include_str!("../templates/element/cookiecutter.json.txt"),
                    organization = organization,
                ),
            ),
            (
                "hooks/README.md",
                include_str!("../templates/element/hooks.md").to_owned(),
            ),
            (
                "spec/spec.md",
                format!(
                    include_str!("../templates/element/spec.md"),
                    organization = organization,
                    name = name,
                ),
            ),
            (
                "{{ cookiecutter.project_slug }}/README.md",
                include_str!("../templates/element/project.md").to_owned(),
            ),
        ],
        kind: Kind::Element(element.clone()),
    }
}
