// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Servers of installed modules, selected directly or by a profile or bundle (FR-181).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ix_discovery::{ActiveServer, DeploymentMetadata, PinnedServer};
use ix_marketplace::lifecycle::{
    Admission, ArtifactPin, ContributionBinding, DeploymentDefinition, Installer, LifecycleError,
    MemberBinding, ReceiptId, ReceiptLease,
};
use ix_marketplace::{ContributionKey, ContributionKind, ContributionRef, ModuleId};
use ix_module::manifest::{ContributionKind as MemberKind, ModuleManifest};
use ix_trace_rs::implements;

use crate::error::{conflict, invalid, unavailable};
use crate::grant::Grant;
use crate::image::{chart_digest, declared_metadata, server_release};
use crate::values::read_bounded;
use crate::{AdmittedChart, DeployError, ImageOptions, Plan, ReleaseName, ServerPackage, Values};

/// Failure to plan an installed profile, bundle or server.
#[derive(Debug, thiserror::Error)]
pub enum ModulePlanError {
    /// The lifecycle denied the selection or one of its members.
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
    /// The selected servers have no valid deployment plan.
    #[error(transparent)]
    Deployment(#[from] DeployError),
}

/// Every binding that produced one planned module release.
///
/// The bindings grant nothing. [`Plan::authorize`] requires them again at operation start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleAuthority(Vec<ContributionBinding>);

impl ModuleAuthority {
    fn new(selection: &ContributionBinding, server: &MemberBinding) -> Self {
        let mut bindings = vec![selection.clone()];
        for binding in server.profiles.iter().chain([&server.binding]) {
            if !bindings.contains(binding) {
                bindings.push(binding.clone());
            }
        }
        Self(bindings)
    }

    /// The selection, the profiles that name the server and the server itself.
    #[must_use]
    pub fn bindings(&self) -> &[ContributionBinding] {
        &self.0
    }
}

/// Current receipt authority of one installation scope.
pub trait ModuleReceipts {
    /// Acquires the lease that covers the start of an operation.
    ///
    /// # Errors
    /// Denies an inactive, stale or untrusted binding.
    fn lease(&self, binding: &ContributionBinding) -> Result<ReceiptLease<'_>, LifecycleError>;
}

impl<A: Admission> ModuleReceipts for Installer<'_, A> {
    fn lease(&self, binding: &ContributionBinding) -> Result<ReceiptLease<'_>, LifecycleError> {
        self.authorize(binding)
    }
}

impl Plan {
    /// Authorizes every module binding of this plan for the start of one operation.
    ///
    /// Keep the leases until the operation has started. A plan without module releases
    /// needs none.
    ///
    /// # Errors
    /// Returns the first denial, before any credential lookup or mutation.
    #[implements("FR-181-AC-5")]
    pub fn authorize<'r>(
        &self,
        receipts: &'r dyn ModuleReceipts,
    ) -> Result<Vec<ReceiptLease<'r>>, ModulePlanError> {
        let mut bindings = Vec::new();
        for release in self.releases() {
            if release.authority.is_none() {
                continue;
            }
            let handoff = release
                .authority::<PinnedServer<ModuleAuthority>>()
                .ok_or_else(|| {
                    unavailable("A planned marketplace release has no receipt to authorize.")
                })?;
            for binding in handoff.lease().bindings() {
                if !bindings.contains(&binding) {
                    bindings.push(binding);
                }
            }
        }
        Ok(bindings
            .into_iter()
            .map(|binding| receipts.lease(binding))
            .collect::<Result<_, _>>()?)
    }
}

/// Administrator-approved bytes of one server and its optional profile layer.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilePin {
    chart: ix_marketplace::ArtifactDigest,
    defaults: Option<ix_marketplace::ArtifactDigest>,
}

/// The pinned servers of one selected profile, bundle or server.
#[derive(Debug)]
pub struct ModuleServers {
    pins: Option<BTreeMap<String, ProfilePin>>,
    selection: ContributionBinding,
    servers: Vec<(ReleaseName, MemberBinding)>,
}

impl ModuleServers {
    /// Resolves an active profile, bundle or server without reading a chart.
    ///
    /// # Errors
    /// Returns the lifecycle denial. Refuses a selection that names no server, or servers
    /// of two modules with one name.
    #[implements("FR-181-AC-2", "FR-181-AC-10")]
    pub fn select<A: Admission>(
        installer: &Installer<'_, A>,
        module: &ModuleId,
        contribution: &ContributionKey,
    ) -> Result<Self, ModulePlanError> {
        let selection = installer.select(module, contribution)?;
        let servers = installer
            .members(&selection)?
            .into_iter()
            .filter(|member| member.binding.contribution.kind == ContributionKind::Server)
            .map(|member| {
                ReleaseName::try_new(member.binding.contribution.name.as_str())
                    .map(|name| (name, member))
            })
            .collect::<Result<Vec<_>, _>>()?;
        refuse_shared_names(servers.iter().map(|(name, _)| name))?;
        if servers.is_empty() {
            return Err(invalid("The selected profile or bundle names no server.").into());
        }
        Ok(Self {
            selection,
            servers,
            pins: None,
        })
    }

    /// Digest of a profile whose servers all belong to its own exact receipt.
    /// An external member needs separate authority and has no single digest.
    #[must_use]
    #[implements("FR-181-AC-12")]
    pub fn profile_digest(&self) -> Option<&ix_marketplace::ArtifactDigest> {
        if self.selection.contribution.kind != ContributionKind::Profile
            || !self.servers.iter().all(|(_, member)| {
                member.binding.receipt == self.selection.receipt
                    && member.binding.module == self.selection.module
            })
        {
            return None;
        }
        self.servers
            .first()
            .map(|(_, member)| &member.artifact.digest)
    }

    /// Require a complete, administrator-supplied set of chart and defaults digests.
    ///
    /// # Errors
    /// Reject a missing or additional server before opening any chart.
    #[implements("FR-181-AC-12")]
    pub fn require_pins(&mut self, pins: &BTreeMap<String, ProfilePin>) -> Result<(), DeployError> {
        if self.servers.len() != pins.len()
            || self.names().any(|name| !pins.contains_key(name.as_str()))
        {
            return Err(invalid("Profile membership differs from machine policy."));
        }
        self.pins = Some(pins.clone());
        Ok(())
    }

    /// Release names of the servers, for reading the operator’s values before any chart.
    pub fn names(&self) -> impl Iterator<Item = &ReleaseName> {
        self.servers.iter().map(|(name, _)| name)
    }

    /// Plans the servers that `keep` admits, from their pinned artifacts.
    ///
    /// # Errors
    /// Returns a lifecycle denial, an invalid definition, chart or defaults file, or a
    /// conflict between two profiles. Refuses a filter that admits no server.
    #[implements("FR-181-AC-2", "FR-181-AC-3", "FR-181-AC-4", "FR-19491-AC-4")]
    pub fn plan<A: Admission<Manifest = ModuleManifest>>(
        &self,
        installer: &Installer<'_, A>,
        cluster: String,
        sites: &BTreeMap<ReleaseName, (PathBuf, Values)>,
        keep: &dyn Fn(&DeploymentMetadata) -> bool,
        options: &ImageOptions<'_>,
    ) -> Result<Plan, ModulePlanError> {
        let mut artifacts = Artifacts {
            installer,
            opened: BTreeMap::new(),
        };
        let mut releases = Vec::new();
        for (name, server) in &self.servers {
            let contribution = ContributionRef {
                module: server.binding.module.clone(),
                kind: MemberKind::Server,
                name: name.as_str().to_owned(),
            };
            let (content, definition) = artifacts.open(&server.binding)?;
            let chart = definition.chart(name.as_str()).ok_or_else(|| {
                unavailable("A selected server supplies no admitted chart definition.")
            })?;
            let archive = content.join(&chart.chart);
            let bytes = read_bounded(&archive)?;
            let digest = chart_digest(&bytes)?;
            let pin = self.pins.as_ref().and_then(|pins| pins.get(name.as_str()));
            if pin.is_some_and(|p| p.chart != digest) {
                return Err(invalid("Chart differs from machine policy.").into());
            }
            let metadata = declared_metadata(&bytes)?;
            if !keep(&metadata) {
                continue;
            }
            let defaults = defaults(&mut artifacts, server)?;
            if pin.is_some_and(|p| p.defaults.as_ref() != defaults.as_ref().map(|(_, d)| d)) {
                return Err(invalid("Profile defaults differ from machine policy.").into());
            }
            let site = sites.get(name).cloned();
            let openshell_defaults_locked = pin.is_some() && defaults.is_some() && site.is_none();
            let defaults = defaults.map(|(values, _)| values);
            let pinned = ActiveServer {
                scope: server.binding.scope.clone(),
                artifact: server.artifact.clone(),
                contribution: contribution.clone(),
                metadata,
                lease: ModuleAuthority::new(&self.selection, server),
            }
            .pin()
            .map_err(|_| conflict("A selected server does not belong to its artifact."))?;
            let mut release = server_release(
                ServerPackage {
                    server: pinned,
                    chart: Some(AdmittedChart {
                        artifact: &server.artifact,
                        contribution: &contribution,
                        digest: &digest,
                        archive: &archive,
                    }),
                    defaults,
                    site,
                },
                options,
            )?;
            let grant = Grant::openshell_module(&release.key, digest.as_str());
            if grant.is_some() && !openshell_defaults_locked {
                return Err(invalid(
                    "The pinned OpenShell chart requires machine-approved profile defaults without site overrides.",
                )
                .into());
            }
            release.grant = grant;
            releases.push(release);
        }
        if releases.is_empty() {
            return Err(invalid("No selected server matches the requested tag filters.").into());
        }
        Ok(Plan::new(cluster, releases)?)
    }
}

/// Refuses servers of different modules that would become one release.
#[implements("FR-181-AC-2")]
fn refuse_shared_names<'a>(
    mut servers: impl Iterator<Item = &'a ReleaseName>,
) -> Result<(), DeployError> {
    let mut names = BTreeSet::new();
    if servers.all(|name| names.insert(name)) {
        Ok(())
    } else {
        Err(conflict(
            "Two selected modules declare a server with one name.",
        ))
    }
}

/// Reads the defaults of the only profile that supplies them for this server.
fn defaults<A: Admission<Manifest = ModuleManifest>>(
    artifacts: &mut Artifacts<'_, '_, A>,
    server: &MemberBinding,
) -> Result<Option<(Values, ix_marketplace::ArtifactDigest)>, ModulePlanError> {
    let mut selected = None;
    for profile in &server.profiles {
        let (content, definition) = artifacts.open(profile)?;
        let Some(file) = definition.defaults(
            profile.contribution.name.as_str(),
            &server.binding.module,
            server.binding.contribution.name.as_str(),
        ) else {
            continue;
        };
        let bytes = read_bounded(&content.join(file))?;
        let values = (Values::parse(&bytes)?, chart_digest(&bytes)?);
        if selected.replace(values).is_some() {
            return Err(conflict("Two selected profiles give defaults to one server.").into());
        }
    }
    Ok(selected)
}

/// Artifacts pinned while their charts and defaults are read.
struct Artifacts<'i, 'a, A: Admission> {
    installer: &'i Installer<'a, A>,
    opened: BTreeMap<ReceiptId, (ArtifactPin, DeploymentDefinition)>,
}

impl<A: Admission<Manifest = ModuleManifest>> Artifacts<'_, '_, A> {
    /// Checks the definition under a current lease on the exact binding.
    fn open(
        &mut self,
        binding: &ContributionBinding,
    ) -> Result<(&Path, &DeploymentDefinition), LifecycleError> {
        let (pin, definition) = match self.opened.entry(binding.receipt) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let manifest = self.installer.manifest(binding.receipt)?;
                let (definition, pin) = self
                    .installer
                    .authorize(binding)?
                    .start(|pin| DeploymentDefinition::read(pin.content(), &manifest))?;
                entry.insert((pin, definition))
            }
        };
        Ok((pin.content(), definition))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ix_trace_rs::trace;

    use super::refuse_shared_names;
    use crate::{DeployErrorCode, ReleaseName};

    #[trace("FR-181-AC-2")]
    #[test]
    fn two_servers_with_one_name_are_refused_and_distinct_names_are_not() {
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| ReleaseName::try_new(name).unwrap())
                .collect::<Vec<_>>()
        };
        refuse_shared_names(names(&["api", "web", "store"]).iter()).unwrap();
        let error = refuse_shared_names(names(&["web", "api", "web"]).iter()).unwrap_err();
        assert_eq!(error.code(), DeployErrorCode::Conflict);
        assert!(error.to_string().contains("one name"), "{error}");
    }
}
