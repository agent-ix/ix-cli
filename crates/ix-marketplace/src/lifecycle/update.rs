// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Which installed modules are behind their catalog, and the one lock that moves them (FR-184).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::PathBuf;

use ix_trace_rs::implements;
use semver::{Version, VersionReq};
use serde::Serialize;
use tempfile::NamedTempFile;

use super::model::{LifecycleCode, LifecycleError, ModuleListing, ReceiptId};
use crate::{
    ArtifactIdentity, CatalogError, CatalogErrorCode, InstallScope, ModuleId, ModuleName,
    ModuleRequest, PublisherId, ResolutionLock,
};

const PINS_FILE: &str = "module-pins.json";

/// The one standing of an active module against its installed catalog source.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "standing", rename_all = "snake_case")]
pub enum ModuleStanding {
    /// No newer version is selectable for this platform.
    Current,
    /// A newer version is selectable.
    Behind {
        /// Version the resolver selects.
        available: Version,
    },
    /// The operator keeps the installed version.
    Pinned,
    /// The installed source does not list the module for this platform.
    Unlisted,
}

/// One active module with its standing.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ModuleStatus {
    /// Exact active artifact.
    pub installed: ArtifactIdentity,
    /// Active receipt, which a rollback selects again.
    pub receipt: ReceiptId,
    /// Standing against the catalog.
    #[serde(flatten)]
    pub standing: ModuleStanding,
}

/// Modules the operator asked to move.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateSelection {
    /// Every module that is behind.
    All,
    /// One named module, with whatever its closure requires.
    One(ModuleId),
}

/// The installed version that a move replaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Replaced {
    /// Installed version.
    pub version: Version,
    /// Its active receipt.
    pub receipt: ReceiptId,
}

/// One module that the update changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleMove {
    /// Moving module.
    pub module: ModuleId,
    /// Replaced version, or `None` for a new dependency.
    pub from: Option<Replaced>,
    /// Version after the update.
    pub to: Version,
}

/// The whole update, ready to present for one approval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleUpdate {
    /// Exact closure to install and activate.
    pub lock: ResolutionLock,
    /// Every module that changes.
    pub moves: Vec<ModuleMove>,
    /// Modules held by a pin.
    pub pinned: Vec<ArtifactIdentity>,
}

/// Outcome of planning an update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdatePlanning {
    /// No selected module has a move.
    NothingToMove,
    /// At least one module moves.
    Ready(Box<ModuleUpdate>),
}

/// Resolve roots and pins into one lock for the selected scope and platform.
pub type Resolve<'a> =
    dyn Fn(&[ModuleRequest], &[ArtifactIdentity]) -> Result<ResolutionLock, CatalogError> + 'a;

/// Give every active module its standing.
///
/// # Errors
/// Returns a catalog failure other than the source not listing a module.
#[implements("FR-184-AC-1", "FR-184-AC-4")]
pub fn standings(
    rows: &[ModuleListing],
    pins: &BTreeSet<ModuleId>,
    resolve: &Resolve<'_>,
) -> Result<Vec<ModuleStatus>, CatalogError> {
    rows.iter()
        .filter(|row| row.activation.is_some())
        .map(|row| {
            let installed = row.artifact.clone();
            let standing = if pins.contains(&installed.module) {
                ModuleStanding::Pinned
            } else {
                standing(&installed, resolve)?
            };
            Ok(ModuleStatus {
                installed,
                receipt: row.receipt,
                standing,
            })
        })
        .collect()
}

fn standing(
    installed: &ArtifactIdentity,
    resolve: &Resolve<'_>,
) -> Result<ModuleStanding, CatalogError> {
    let root = request(installed, ">=")?;
    match resolve(&[root], &[]) {
        Ok(lock) => Ok(lock
            .artifacts()
            .iter()
            .map(|node| node.identity())
            .find(|identity| identity.module == installed.module)
            .filter(|identity| identity.version > installed.version)
            .map_or(ModuleStanding::Current, |identity| ModuleStanding::Behind {
                available: identity.version.clone(),
            })),
        Err(error)
            if matches!(
                error.code(),
                CatalogErrorCode::ModuleMissing | CatalogErrorCode::IncompatibleCandidate
            ) =>
        {
            Ok(ModuleStanding::Unlisted)
        }
        Err(error) => Err(error),
    }
}

/// A root that keeps the module's installed source.
fn request(installed: &ArtifactIdentity, operator: &str) -> Result<ModuleRequest, CatalogError> {
    let invalid = || {
        CatalogError::new(
            CatalogErrorCode::SelectionInvalid,
            "an installed module identity cannot be requested",
        )
    };
    Ok(ModuleRequest {
        name: ModuleName::try_new(installed.module.name()).map_err(|_| invalid())?,
        publisher: Some(
            PublisherId::try_new(installed.module.publisher()).map_err(|_| invalid())?,
        ),
        version: VersionReq::parse(&format!("{operator}{}", installed.version))
            .map_err(|_| invalid())?,
        source: Some(installed.source.clone()),
    })
}

/// Plan one lock that moves the selection.
///
/// A named module moves only when its standing in `statuses` is `behind`.
///
/// # Errors
/// Returns a resolution failure, which leaves every module in place.
#[implements("FR-184-AC-2", "FR-184-AC-4")]
pub fn plan_update(
    statuses: &[ModuleStatus],
    selection: &UpdateSelection,
    resolve: &Resolve<'_>,
) -> Result<UpdatePlanning, CatalogError> {
    let selected = |status: &ModuleStatus| {
        matches!(status.standing, ModuleStanding::Behind { .. })
            && match selection {
                UpdateSelection::All => true,
                UpdateSelection::One(module) => status.installed.module == *module,
            }
    };
    if !statuses.iter().any(selected) {
        return Ok(UpdatePlanning::NothingToMove);
    }
    let pinned: Vec<_> = statuses
        .iter()
        .filter(|status| status.standing == ModuleStanding::Pinned)
        .map(|status| status.installed.clone())
        .collect();
    // A named update moves its own closure; every other module keeps its version.
    let closure: BTreeSet<ModuleId> = match selection {
        UpdateSelection::All => BTreeSet::new(),
        UpdateSelection::One(_) => {
            let roots = statuses
                .iter()
                .filter(|status| selected(status))
                .map(|status| request(&status.installed, ">"))
                .collect::<Result<Vec<_>, _>>()?;
            resolve(&roots, &pinned)?
                .artifacts()
                .iter()
                .map(|node| node.identity().module.clone())
                .collect()
        }
    };
    // Every listed module is a root, so that dependants get edges to the new receipts.
    let roots = statuses
        .iter()
        .filter_map(|status| {
            let operator = match (&status.standing, selection) {
                (ModuleStanding::Unlisted, _) => return None,
                (ModuleStanding::Pinned, _) => "=",
                (ModuleStanding::Current | ModuleStanding::Behind { .. }, UpdateSelection::All) => {
                    ">="
                }
                (
                    ModuleStanding::Current | ModuleStanding::Behind { .. },
                    UpdateSelection::One(_),
                ) => {
                    if selected(status) {
                        ">"
                    } else if closure.contains(&status.installed.module) {
                        return None;
                    } else {
                        "="
                    }
                }
            };
            Some(request(&status.installed, operator))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let lock = resolve(&roots, &pinned)?;
    let moves: Vec<_> = lock
        .artifacts()
        .iter()
        .map(|node| node.identity())
        .filter_map(|identity| {
            let from = statuses
                .iter()
                .find(|status| status.installed.module == identity.module)
                .map(|status| Replaced {
                    version: status.installed.version.clone(),
                    receipt: status.receipt,
                });
            (from.as_ref().map(|from| &from.version) != Some(&identity.version)).then(|| {
                ModuleMove {
                    module: identity.module.clone(),
                    from,
                    to: identity.version.clone(),
                }
            })
        })
        .collect();
    Ok(if moves.is_empty() {
        UpdatePlanning::NothingToMove
    } else {
        UpdatePlanning::Ready(Box::new(ModuleUpdate {
            lock,
            moves,
            pinned,
        }))
    })
}

/// The operator's pins, one set per installation scope.
pub struct ModulePins {
    path: PathBuf,
    scope: PathBuf,
}

impl ModulePins {
    /// Select the pins of one scope.
    #[must_use]
    pub fn new(scope: &InstallScope) -> Self {
        Self {
            path: scope.state_root().join(PINS_FILE),
            scope: scope
                .project_root()
                .unwrap_or_else(|| scope.state_root())
                .to_owned(),
        }
    }

    /// Read the pinned modules of this scope.
    ///
    /// # Errors
    /// Returns a state or storage error. An absent file has no pins.
    pub fn read(&self) -> Result<BTreeSet<ModuleId>, LifecycleError> {
        Ok(self.all()?.remove(&self.scope).unwrap_or_default())
    }

    /// Add or remove one pin.
    ///
    /// # Errors
    /// Returns a state or storage error and leaves the earlier file.
    #[implements("FR-184-AC-4")]
    pub fn set(&self, module: ModuleId, pinned: bool) -> Result<(), LifecycleError> {
        let mut all = self.all()?;
        let pins = all.entry(self.scope.clone()).or_default();
        if pinned {
            pins.insert(module);
        } else {
            pins.remove(&module);
        }
        self.publish(&all).map_err(|_| {
            LifecycleError::new(
                LifecycleCode::StorageUnavailable,
                "Could not write the module pins.",
            )
        })
    }

    fn all(&self) -> Result<BTreeMap<PathBuf, BTreeSet<ModuleId>>, LifecycleError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(_) => {
                return Err(LifecycleError::new(
                    LifecycleCode::StorageUnavailable,
                    "Could not read the module pins.",
                ));
            }
        };
        serde_json::from_slice(&bytes).map_err(|_| {
            LifecycleError::new(LifecycleCode::StateInvalid, "The module pins are invalid.")
        })
    }

    fn publish(&self, all: &BTreeMap<PathBuf, BTreeSet<ModuleId>>) -> io::Result<()> {
        let directory = self
            .path
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut file = NamedTempFile::new_in(directory)?;
        file.write_all(&serde_json::to_vec(all)?)?;
        file.persist(&self.path)?;
        Ok(())
    }
}
