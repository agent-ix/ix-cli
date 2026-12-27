// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The catalog that the standard download carries, copied from the official one.

use std::path::Path;

use ix_marketplace::{
    CatalogEntry, CatalogError, CatalogIndex, CatalogSource, DependencyRequirement,
    MAX_PACKAGE_BYTES, ModuleId, PackageFetcher, Withdrawal, WithdrawalStatus, write_index,
};
use ix_trace_rs::implements;

use crate::{Artifact, Code, Error, Result, digest, publish};

/// Name of the starter bundle, whose publisher operates the official catalog (FR-187).
const STARTER: &str = "starter";

/// A published release with its qualified module.
type Listing<'a> = (ModuleId, &'a CatalogEntry);

/// Copies the newest release of `agent-ix/starter` and the releases that it requires, with their
/// packages for every platform, from the official catalog into the empty `output`.
///
/// The index is written last. After a refusal the directory has none, so [`crate::archive`]
/// refuses it too.
///
/// # Errors
/// Refuses a directory with files, a set that the catalog does not list completely or
/// that has a withdrawn release, and a package that differs from its digest.
#[implements("FR-214-AC-16")]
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
    let selected = select(&published)?;

    let limit = usize::try_from(MAX_PACKAGE_BYTES)
        .map_err(|_| Error::new(Code::Platform, "this platform cannot hold a package"))?;
    let mut packages = Vec::new();
    for (module, entry) in &selected {
        let Some(release) = entry.release() else {
            continue;
        };
        for artifact in &release.artifacts {
            let (Some(assets), Some(location)) = (&release.packages, &artifact.location) else {
                let message = format!("the catalog names no GitHub release for {module}");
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
            packages.push(Artifact { file, sha256 });
        }
    }
    let entries = selected.into_iter().map(|(_, entry)| entry.clone());
    let index = CatalogIndex::try_with_declarations(
        published.publisher().clone(),
        entries.collect(),
        published.declarations(),
    )?;
    write_index(output, &index)?;
    Ok(packages)
}

/// The bundle and exactly the releases that it requires, if the set is complete.
fn select(index: &CatalogIndex) -> Result<Vec<Listing<'_>>> {
    let bundle = qualified(index.publisher().as_str(), STARTER)?;
    let incomplete = |message: String| Err(Error::new(Code::Inputs, message));
    let mut releases: Vec<Listing<'_>> = Vec::new();
    for (publisher, entry) in index.published_entries() {
        if entry.release().is_some() {
            let module = qualified(publisher.as_str(), entry.name().as_str())?;
            releases.push((module, entry));
        }
    }
    let newest = releases
        .iter()
        .filter(|(module, _)| *module == bundle)
        .max_by_key(|(_, entry)| entry.version());
    let Some(newest) = newest else {
        return incomplete(format!("the official catalog has no release of {bundle}"));
    };
    let mut selected = vec![newest.clone()];
    for requirement in requirements(newest) {
        let mut matching = releases
            .iter()
            .filter(|listing| satisfies(requirement, listing));
        let (Some(member), None) = (matching.next(), matching.next()) else {
            return incomplete(format!(
                "{bundle} does not require exactly one listed release of {}",
                requirement.module
            ));
        };
        selected.push(member.clone());
    }
    let withdrawals = index.declarations().withdrawals;
    for listing in &selected {
        let (module, entry) = listing;
        for requirement in requirements(listing) {
            if !selected.iter().any(|other| satisfies(requirement, other)) {
                return incomplete(format!(
                    "{module} needs {} {}, which {bundle} does not contain",
                    requirement.module, requirement.version
                ));
            }
        }
        let withdrawn = |withdrawal: &Withdrawal| {
            withdrawal.module == *module
                && withdrawal.version == *entry.version()
                && withdrawal.status != WithdrawalStatus::Lifted
        };
        if withdrawals.iter().any(withdrawn) {
            return incomplete(format!("{module} {} is withdrawn", entry.version()));
        }
    }
    Ok(selected)
}

fn qualified(publisher: &str, name: &str) -> Result<ModuleId> {
    ModuleId::try_new(publisher, name).map_err(|error| Error::new(Code::Inputs, error.to_string()))
}

fn requirements<'a>((_, entry): &Listing<'a>) -> &'a [DependencyRequirement] {
    entry
        .release()
        .map_or(&[], |release| release.dependencies.as_slice())
}

fn satisfies(requirement: &DependencyRequirement, (module, entry): &Listing<'_>) -> bool {
    *module == requirement.module && requirement.version.matches(entry.version())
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
