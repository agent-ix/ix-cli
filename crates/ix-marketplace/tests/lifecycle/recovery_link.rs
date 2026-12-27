// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Versioned local candidates for tests of the lifecycle writer and recovery.

use std::fs;
use std::path::{Path, PathBuf};

use ix_marketplace::ResolutionLock;
use ix_marketplace::lifecycle::{
    Admission, ArtifactAccess, Installer, LifecycleControl, LifecycleError, LinkCandidate,
    Publication, Uninterrupted,
};

use super::fixture::{Catalog, Fixture, Manifest, Package};

pub(super) struct LinkRelease<'a> {
    pub(super) directory: PathBuf,
    name: &'a str,
    version: &'a str,
    manifest: Manifest,
}

impl<'a> LinkRelease<'a> {
    pub(super) fn publish(
        fixture: &Fixture,
        name: &'a str,
        version: &'a str,
        manifest: Manifest,
    ) -> Self {
        let label = format!("{name}-{version}");
        let directory = fixture.link_dir_with(&label, &manifest);
        fs::write(directory.join("payload.txt"), label).unwrap();
        Self {
            directory,
            name,
            version,
            manifest,
        }
    }

    pub(super) fn reopen(root: &Path, name: &'a str, version: &'a str, manifest: Manifest) -> Self {
        Self {
            directory: root.with_file_name(format!("{name}-{version}")),
            name,
            version,
            manifest,
        }
    }

    pub(super) fn capture<A: Admission>(
        &self,
        installer: &Installer<'_, A>,
        catalog: &Catalog,
    ) -> Result<(ResolutionLock, LinkCandidate), LifecycleError> {
        let candidate = installer.capture_link(&self.directory, &Uninterrupted)?;
        let package = Package::linked_release(
            candidate.digest(),
            self.name,
            self.version,
            self.manifest.clone(),
        );
        Ok((catalog.lock(&[&package]), candidate))
    }

    pub(super) fn install<A: Admission>(
        &self,
        installer: &Installer<'_, A>,
        catalog: &Catalog,
        activate: bool,
        control: &dyn LifecycleControl,
    ) -> Result<Publication, LifecycleError> {
        let (lock, candidate) = self.capture(installer, catalog)?;
        let plan = installer.plan(lock, activate, Some(&candidate))?;
        let approval = plan.authorize(|_| true)?;
        installer.install(
            &plan,
            &approval,
            Some(candidate),
            ArtifactAccess::Offline,
            control,
        )
    }
}
