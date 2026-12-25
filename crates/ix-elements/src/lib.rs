// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Element sources, pinned repository templates and safe scaffolding
//! (FR-144 to FR-148).
//!
//! Tap elements and marketplace contributions both reach the scaffold path as
//! the public [`ix_module::manifest::ElementContribution`].

#![forbid(unsafe_code)]

mod builtin;
mod contribution;
mod discovery;
mod error;
mod files;
mod github;
mod project;
mod scaffold;
mod tap;
mod template;
mod tools;

pub use builtin::{
    BuiltinRepository, ELEMENT_TOPIC, ElementType, IX_MODULE, IX_MODULE_DESCRIPTION,
    element_repository, module_repository,
};
pub use contribution::{ElementSelector, SelectedContribution, element_selector};
pub use discovery::{ElementCache, ElementDiscovery, ElementEntry, RepositoryListing, TapElements};
pub use error::{ContributionError, ElementError, ElementErrorCode};
pub use github::{GitHub, GitHubToken};
pub use project::{Organization, Project, ProjectName, RepositorySteps};
pub use scaffold::{Template, require_vacant, scaffold};
pub use tap::{ElementTap, ROOT_TAP, TapStore};
pub use template::{TemplateAccess, TemplateCheckout, TemplateStore, validate_template};
pub use tools::Tools;
