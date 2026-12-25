// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Stable element diagnostics (FR-144 to FR-148).

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use ix_marketplace::lifecycle::LifecycleError;

/// Conditions an elements caller can distinguish without parsing a message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ElementErrorCode {
    /// Tap text is not a supported GitHub organization or repository.
    TapInvalid,
    /// The root tap cannot be removed.
    TapProtected,
    /// The tap file cannot be read as a tap list.
    TapsInvalid,
    /// An IX-owned file or directory could not be read or written.
    StorageFailed,
    /// A tap did not supply a complete repository list.
    DiscoveryFailed,
    /// Offline use needs metadata or a template that is not cached.
    OfflineMissing,
    /// No configured source supplies the selected element.
    ElementUnknown,
    /// A project, element, organization or module name is unusable.
    NameInvalid,
    /// The template repository or revision could not be read.
    TemplateUnavailable,
    /// The template does not have a supported structure.
    TemplateInvalid,
    /// A required external program is not installed.
    ToolUnavailable,
    /// The template renderer failed.
    RenderFailed,
    /// The rendered output is not one project directory.
    OutputInvalid,
    /// The destination already exists.
    DestinationOccupied,
    /// The project could not be published to its destination.
    PublishFailed,
    /// The published project could not be committed or given a remote.
    RepositoryFailed,
}

impl ElementErrorCode {
    /// Returns every stable element code.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::TapInvalid,
            Self::TapProtected,
            Self::TapsInvalid,
            Self::StorageFailed,
            Self::DiscoveryFailed,
            Self::OfflineMissing,
            Self::ElementUnknown,
            Self::NameInvalid,
            Self::TemplateUnavailable,
            Self::TemplateInvalid,
            Self::ToolUnavailable,
            Self::RenderFailed,
            Self::OutputInvalid,
            Self::DestinationOccupied,
            Self::PublishFailed,
            Self::RepositoryFailed,
        ]
    }

    /// Returns the machine-readable spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TapInvalid => "element_tap_invalid",
            Self::TapProtected => "element_tap_protected",
            Self::TapsInvalid => "element_taps_invalid",
            Self::StorageFailed => "element_storage_failed",
            Self::DiscoveryFailed => "element_discovery_failed",
            Self::OfflineMissing => "element_offline_missing",
            Self::ElementUnknown => "element_unknown",
            Self::NameInvalid => "element_name_invalid",
            Self::TemplateUnavailable => "element_template_unavailable",
            Self::TemplateInvalid => "element_template_invalid",
            Self::ToolUnavailable => "element_tool_unavailable",
            Self::RenderFailed => "element_render_failed",
            Self::OutputInvalid => "element_output_invalid",
            Self::DestinationOccupied => "element_destination_occupied",
            Self::PublishFailed => "element_publish_failed",
            Self::RepositoryFailed => "element_repository_failed",
        }
    }

    /// Looks up a stable spelling.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == code)
    }
}

/// An element failure with a stable code and credential-free context.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ElementError {
    code: ElementErrorCode,
    message: Box<str>,
    context: BTreeMap<&'static str, String>,
}

impl ElementError {
    pub(crate) fn new(code: ElementErrorCode, message: impl Into<Box<str>>) -> Self {
        Self {
            code,
            message: message.into(),
            context: BTreeMap::new(),
        }
    }

    pub(crate) fn storage(operation: &str, path: &Path, error: &io::Error) -> Self {
        Self::new(
            ElementErrorCode::StorageFailed,
            format!("Could not {operation} {}.", path.display()),
        )
        .with_context("io", error.kind().to_string())
    }

    pub(crate) fn with_context(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.context.insert(key, value.into());
        self
    }

    /// Returns the stable condition.
    #[must_use]
    pub const fn code(&self) -> ElementErrorCode {
        self.code
    }

    /// Returns safe diagnostic context, such as `tap`, `path`, `step` or `tool`.
    #[must_use]
    pub const fn context(&self) -> &BTreeMap<&'static str, String> {
        &self.context
    }
}

/// A failure while scaffolding an installed marketplace element.
#[derive(Debug, thiserror::Error)]
pub enum ContributionError {
    /// The template or project could not be used.
    #[error(transparent)]
    Element(#[from] ElementError),
    /// The module lifecycle denied use of the contribution.
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::ElementErrorCode;

    #[test]
    fn codes_are_distinct_and_round_trip() {
        let spellings: BTreeSet<_> = ElementErrorCode::all()
            .iter()
            .map(|code| code.as_str())
            .collect();
        assert_eq!(spellings.len(), ElementErrorCode::all().len());
        for code in ElementErrorCode::all() {
            assert_eq!(ElementErrorCode::from_code(code.as_str()), Some(*code));
        }
        assert_eq!(ElementErrorCode::from_code("element_other"), None);
    }
}
