// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Element contributions of installed modules (FR-146).

use std::path::PathBuf;

use ix_marketplace::lifecycle::{
    Admission, ArtifactPin, ContributionBinding, Installer, LifecycleCode, LifecycleError,
};
use ix_marketplace::{ContributionKey, ContributionKind, ContributionName, ModuleId};
use ix_module::manifest::{ElementContribution, MANIFEST_FILE, ModuleManifest};
use ix_trace_rs::implements;

use crate::files;
use crate::scaffold::{Stage, Template};
use crate::{ContributionError, ElementError, ElementErrorCode, Project, Tools};

/// One element of a qualified module.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElementSelector {
    /// The module that declares the element.
    pub module: ModuleId,
    /// The declared element name.
    pub element: ContributionName,
}

/// Reads a `<publisher>/<module>:<element>` selector.
///
/// # Errors
/// Returns `element_name_invalid` for other text.
pub fn element_selector(selector: &str) -> Result<ElementSelector, ElementError> {
    ContributionKey::qualified(ContributionKind::Element, selector)
        .map(|(module, key)| ElementSelector {
            module,
            element: key.name,
        })
        .ok_or_else(|| {
            ElementError::new(
                ElementErrorCode::NameInvalid,
                "A marketplace element is written as '<publisher>/<module>:<element>'.",
            )
        })
}

/// An element read under one exact receipt and activation.
///
/// The selection grants nothing later. [`Self::scaffold`] requires the same binding again.
#[derive(Debug)]
pub struct SelectedContribution {
    binding: ContributionBinding,
    element: ElementContribution,
}

impl SelectedContribution {
    /// Selects an active element and reads its declaration from the verified artifact.
    ///
    /// # Errors
    /// Returns the lifecycle condition that denies use.
    #[implements("FR-146-AC-4")]
    pub fn select<A: Admission>(
        installer: &Installer<'_, A>,
        selector: &ElementSelector,
    ) -> Result<Self, LifecycleError> {
        let key = ContributionKey {
            kind: ContributionKind::Element,
            name: selector.element.clone(),
        };
        let binding = installer.select(&selector.module, &key)?;
        let (element, _pin) = installer
            .authorize(&binding)?
            .start(|pin| declared(pin, &selector.element))?;
        Ok(Self { binding, element })
    }

    /// Returns the pinned template named by the module.
    #[must_use]
    pub fn element(&self) -> &ElementContribution {
        &self.element
    }

    /// Creates one repository after authorizing the selected binding again.
    ///
    /// The lease covers the start of staging. The artifact stays pinned until the
    /// scaffold ends.
    ///
    /// # Errors
    /// Returns a lifecycle denial before any stage exists, or the scaffold failure.
    #[implements("FR-146-AC-4")]
    pub fn scaffold<A: Admission>(
        &self,
        installer: &Installer<'_, A>,
        project: &Project,
        template: &Template,
        tools: &Tools,
    ) -> Result<PathBuf, ContributionError> {
        let (stage, _pin) = installer
            .authorize(&self.binding)?
            .start(|_| Ok(Stage::begin(project, template)))?;
        Ok(stage?.complete(project, template, tools)?)
    }
}

fn declared(
    pin: &ArtifactPin,
    name: &ContributionName,
) -> Result<ElementContribution, LifecycleError> {
    files::read(&pin.content().join(MANIFEST_FILE))
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|source| ModuleManifest::parse(&source).ok())
        .and_then(|manifest| {
            manifest
                .elements
                .into_iter()
                .find(|element| element.name == name.as_str())
        })
        .ok_or_else(|| {
            LifecycleError::new(
                LifecycleCode::StateInvalid,
                "The installed module does not declare the selected element.",
            )
        })
}
