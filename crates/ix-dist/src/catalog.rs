// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The catalog that the standard download carries, copied from the official one.

use std::collections::BTreeSet;
use std::path::Path;

use ix_marketplace::{
    CatalogCache, CatalogEntry, CatalogError, CatalogFetcher, CatalogIndex, CatalogSource,
    InstallScope, MAX_PACKAGE_BYTES, Marketplace, ModuleId, ModuleRequest, PackageFetcher,
    ResolutionRequest, SearchMode, write_index,
};
use ix_trace_rs::implements;
use semver::VersionReq;

use crate::record::{Platform, SPECIFICATIONS};
use crate::{Artifact, Code, Error, Result, digest, publish, specifications};

/// Name of the starter bundle, whose publisher operates the official catalog (FR-187).
const STARTER: &str = "starter";
/// Name of the module that installs the specification modules (FR-187).
const QUOIN: &str = "quoin";

/// Copies the newest full release of `agent-ix/starter` and the releases that `ix` selects with
/// it, with their packages for every platform, from the official catalog into the empty `output`.
/// The specification modules of its Quoin go into `spec-modules` there. Returns the packages.
///
/// The index is written last. After a refusal the directory has none, so [`crate::archive`]
/// refuses it too.
///
/// # Errors
/// Refuses a directory with files, a release that does not resolve on one of its platforms, a
/// package that cannot be fetched or differs from its digest, and a set whose Quoin does not run
/// here or does not install its specification modules.
#[implements("FR-214-AC-16", "FR-214-AC-17")]
pub fn bundled_catalog(fetcher: &impl PackageFetcher, output: &Path) -> Result<Vec<Artifact>> {
    let mut present = output.read_dir().map_err(Error::storage(output))?;
    if present.next().is_some() {
        let message = format!("{} is not empty", output.display());
        return Err(Error::new(Code::Inputs, message));
    }
    let source = CatalogSource::official()?;
    let bytes = fetcher.fetch(&source)?;
    let published = CatalogIndex::decode(&bytes)?;
    published.permitted_by(&source)?;
    let selected = select(&source, &published, bytes)?;

    let limit = usize::try_from(MAX_PACKAGE_BYTES)
        .map_err(|_| Error::new(Code::Platform, "this platform cannot hold a package"))?;
    let here = Platform::host()?.module_platform();
    let mut quoin = None;
    let mut packages = Vec::new();
    for entry in &selected {
        let Some(release) = entry.release() else {
            continue;
        };
        for artifact in &release.artifacts {
            let (Some(assets), Some(location)) = (&release.packages, &artifact.location) else {
                let message = format!(
                    "the catalog names no GitHub release for {}",
                    entry.name().as_str()
                );
                return Err(Error::new(Code::Inputs, message));
            };
            let package = fetcher.fetch_release_asset(assets, location, limit)?;
            let sha256 = digest(&package);
            if artifact.digest.as_str() != format!("sha256:{sha256}") {
                let message = format!("{} differs from its catalog entry", location.as_str());
                return Err(Error::new(Code::Mismatch, message));
            }
            let file = location.as_str().to_owned();
            publish(&output.join(&file), &package)?;
            if entry.name().as_str() == QUOIN && artifact.platform.as_str() == here {
                quoin = Some(package);
            }
            packages.push(Artifact { file, sha256 });
        }
    }
    let quoin = quoin.ok_or_else(|| {
        let message = format!("the starter set has no {QUOIN} package for {here}");
        Error::new(Code::Inputs, message)
    })?;
    specifications::install(&quoin, &output.join(SPECIFICATIONS))?;
    let entries = selected.into_iter().cloned();
    let index = CatalogIndex::try_with_declarations(
        published.publisher().clone(),
        entries.collect(),
        published.declarations(),
    )?;
    write_index(output, &index)?;
    Ok(packages)
}

/// The newest full release of the bundle and what `ix install` selects with it on its platforms.
fn select<'a>(
    source: &CatalogSource,
    index: &'a CatalogIndex,
    bytes: Vec<u8>,
) -> Result<Vec<&'a CatalogEntry>> {
    let publisher = index.publisher();
    let entries: Vec<_> = index.published_entries().collect();
    let bundles = entries
        .iter()
        .filter(|(owner, entry)| *owner == publisher && entry.name().as_str() == STARTER);
    let newest = bundles
        .filter(|(_, entry)| VersionReq::STAR.matches(entry.version()))
        .filter_map(|(_, entry)| entry.release().map(|release| (*entry, release)))
        .max_by_key(|(entry, _)| entry.version());
    let Some((starter, release)) = newest else {
        let message = format!("the official catalog has no release of {publisher}/{STARTER}");
        return Err(Error::new(Code::Inputs, message));
    };
    let exact = VersionReq::parse(&format!("={}", starter.version()))
        .map_err(|error| Error::new(Code::Inputs, error.to_string()))?;
    let roots = [ModuleRequest {
        name: starter.name().clone(),
        publisher: Some(publisher.clone()),
        version: exact,
        source: None,
    }];

    let state = tempfile::tempdir().map_err(Error::storage(Path::new(STARTER)))?;
    let scope = InstallScope::user(state.path())?;
    let cache = CatalogCache::new(state.path().join("catalogs"));
    let marketplace = Marketplace::try_new([source.clone()], cache, Fetched(bytes))?;
    let mut selected = BTreeSet::new();
    for artifact in &release.artifacts {
        let request = ResolutionRequest {
            scope: &scope,
            platform: &artifact.platform,
            roots: &roots,
            pins: &[],
        };
        let resolution = marketplace
            .resolve(request, SearchMode::CacheFirst, 0)
            .map_err(|error| {
                let platform = artifact.platform.as_str();
                let message = format!("{STARTER} {} on {platform}: ", starter.version());
                Error::new(Code::Inputs, message + &Error::from(error).to_string())
            })?;
        for locked in resolution.into_lock().artifacts() {
            let identity = locked.identity();
            selected.insert((identity.module.clone(), identity.version.clone()));
        }
    }
    let chosen = entries.into_iter().filter(|(owner, entry)| {
        ModuleId::try_new(owner.as_str(), entry.name().as_str())
            .is_ok_and(|module| selected.contains(&(module, entry.version().clone())))
    });
    Ok(chosen.map(|(_, entry)| entry).collect())
}

/// The index that was read once, so the selection and the copy see the same catalog.
struct Fetched(Vec<u8>);

impl CatalogFetcher for Fetched {
    fn fetch(&self, _: &CatalogSource) -> std::result::Result<Vec<u8>, CatalogError> {
        Ok(self.0.clone())
    }
}

impl From<CatalogError> for Error {
    fn from(error: CatalogError) -> Self {
        let context: Vec<_> = error
            .context()
            .iter()
            .map(|(key, value)| format!("; {key}={value}"))
            .collect();
        Self::new(
            Code::Inputs,
            format!("{}: {error}{}", error.code().as_str(), context.concat()),
        )
    }
}
