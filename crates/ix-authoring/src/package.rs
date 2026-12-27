// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Publication of a package and its catalog release into a local directory (FR-138).

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use ix_marketplace::lifecycle::ArtifactLimits;
use ix_marketplace::{
    ArtifactDigest, CatalogEntry, CatalogError, CatalogErrorCode, CatalogIndex, CatalogRelease,
    ContributionKind, INDEX_FILENAME, ModuleName, PackageLocation, PlatformArtifact, PublisherId,
    StagedIndex,
};
use ix_module::manifest;
use ix_trace_rs::implements;
use semver::Version;
use serde::Serialize;
use tempfile::NamedTempFile;

use crate::{AuthoringError, InspectedModule};

/// Published package and the index that lists it.
#[derive(Debug, Serialize)]
pub struct PackageReport<'a> {
    /// Qualified module identity.
    pub module: &'a manifest::ModuleId,
    /// Released version.
    pub version: &'a Version,
    /// Platform of the package.
    pub platform: &'a str,
    /// Digest of the package bytes.
    pub digest: ArtifactDigest,
    /// Package file.
    pub package: PathBuf,
    /// Marketplace index that lists the package.
    pub index: PathBuf,
}

/// Writes the module's package to `output` and lists it in the index there.
///
/// # Errors
/// Returns a refusal before writing when the output directory is unsuitable or the
/// index holds a conflicting release. An I/O failure leaves the index unchanged.
#[implements("FR-138-AC-2", "FR-138-AC-3", "FR-138-AC-4", "FR-138-AC-6")]
pub fn publish_package<'a>(
    module: &'a InspectedModule,
    output: &Path,
) -> Result<PackageReport<'a>, AuthoringError> {
    let output = output.canonicalize()?;
    if output.starts_with(module.source()) {
        return Err(AuthoringError::OutputInsideModule);
    }
    let package = module.candidate().package(ArtifactLimits::default())?;
    let report = module.report();
    let file = format!(
        "{}-{}-{}.tar",
        report.module.name(),
        report.version.to_string().replace('+', "_"),
        report.platform.replace('/', "-"),
    );
    let artifact = PlatformArtifact {
        platform: module.platform().clone(),
        digest: package.digest().clone(),
        location: Some(PackageLocation::try_from(file.clone())?),
    };

    // Held until both files are published.
    let writers = File::open(&output)?;
    writers.lock()?;
    let index = output.join(INDEX_FILENAME);
    let current = if index.symlink_metadata().is_ok() {
        Some(CatalogIndex::read_file(&index)?)
    } else {
        None
    };
    let next = release(module, artifact, current.as_ref())?;
    // A refusal of the new index must leave the package unpublished.
    let next = if current.as_ref() == Some(&next) {
        None
    } else {
        Some(StagedIndex::new(&output, &next)?)
    };
    let destination = output.join(file);
    let mut temporary = NamedTempFile::new_in(&output)?;
    temporary.write_all(package.bytes())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(&destination)
        .map_err(|error| error.error)?;
    if let Some(next) = next {
        next.publish()?;
    }
    Ok(PackageReport {
        module: report.module,
        version: report.version,
        platform: report.platform,
        digest: package.digest().clone(),
        package: destination,
        index,
    })
}

/// Adds the artifact to the current index without changing any published release.
#[implements("FR-138-AC-3")]
fn release(
    module: &InspectedModule,
    artifact: PlatformArtifact,
    current: Option<&CatalogIndex>,
) -> Result<CatalogIndex, AuthoringError> {
    let manifest = module.admitted().manifest();
    let publisher = PublisherId::try_new(manifest.id.publisher())?;
    let name = ModuleName::try_new(manifest.id.name())?;
    let conflict =
        || AuthoringError::ReleaseConflict(format!("{} {}", manifest.id, manifest.version));
    if current.is_some_and(|index| *index.publisher() != publisher) {
        return Err(CatalogError::new(
            CatalogErrorCode::PublisherMismatch,
            "the output index belongs to another publisher",
        )
        .into());
    }
    let mut entries = current.map_or_else(Vec::new, |index| index.entries().to_vec());
    let clobbers = entries
        .iter()
        .filter_map(CatalogEntry::release)
        .flat_map(|release| &release.artifacts)
        .any(|other| other.digest != artifact.digest && same_file(other, &artifact));
    if clobbers {
        return Err(conflict());
    }
    let mut kinds: Vec<ContributionKind> = module
        .contributions()
        .iter()
        .map(|declaration| declaration.key.kind)
        .collect();
    kinds.dedup();
    let previous = entries
        .iter()
        .position(|entry| {
            entry.publisher().is_none()
                && *entry.name() == name
                && *entry.version() == manifest.version
        })
        .map(|position| entries.remove(position));
    let mut release = CatalogRelease {
        host: Some(manifest.compatibility.host.clone()),
        packages: None,
        artifacts: Vec::new(),
        dependencies: Vec::new(),
        contributions: module.contributions().to_vec(),
    };
    if let Some(entry) = &previous {
        if entry.contributions() != kinds {
            return Err(conflict());
        }
        if let Some(current) = entry.release() {
            if current.contributions != release.contributions || current.host != release.host {
                return Err(conflict());
            }
            release.clone_from(current);
        }
    }
    match release
        .artifacts
        .iter()
        .find(|existing| existing.platform == artifact.platform)
    {
        Some(existing) if existing.digest != artifact.digest => return Err(conflict()),
        Some(_) => {}
        None => release.artifacts.push(artifact),
    }
    entries.push(match previous {
        Some(entry) if entry.release() == Some(&release) => entry,
        // A review covers only the artifacts that it saw.
        Some(entry) => entry.without_review().with_release(release),
        None => CatalogEntry::new(name, manifest.version.clone(), kinds).with_release(release),
    });
    let declarations = current.map(CatalogIndex::declarations).unwrap_or_default();
    Ok(CatalogIndex::try_with_declarations(
        publisher,
        entries,
        declarations,
    )?)
}

/// Reports whether two artifacts name one file, also on a case-insensitive disk.
fn same_file(left: &PlatformArtifact, right: &PlatformArtifact) -> bool {
    match (&left.location, &right.location) {
        (Some(left), Some(right)) => left.as_str().eq_ignore_ascii_case(right.as_str()),
        _ => false,
    }
}
