// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Deterministic resolution over bound catalog snapshots (FR-085).

use std::collections::{BTreeMap, BTreeSet};

use ix_trace_rs::implements;
use semver::{Version, VersionReq};

use crate::index::newest_first;
use crate::lock::{MAX_LOCK_ARTIFACTS, check_cycles};
use crate::release::declares;
use crate::storage::Snapshot;
use crate::{
    ArtifactIdentity, CatalogEntry, CatalogError, CatalogErrorCode, CatalogRelease,
    CatalogSourceId, ContributionRef, InstallScope, LockedArtifact, ModuleId, ModuleName,
    PlatformArtifact, PublisherId, ResolutionLock, TargetPlatform,
};

const MAX_CHOICES: usize = 4096;

/// Root module request, with either a qualified or an unqualified name.
#[derive(Clone, Debug)]
pub struct ModuleRequest {
    /// Module name within a publisher.
    pub name: ModuleName,
    /// Publisher restriction, if supplied by the caller.
    pub publisher: Option<PublisherId>,
    /// Allowed semantic versions.
    pub version: VersionReq,
    /// Explicit source restriction for this module.
    pub source: Option<CatalogSourceId>,
}

/// Caller-selected input to one scoped resolution.
#[derive(Clone, Copy, Debug)]
pub struct ResolutionRequest<'a> {
    /// Host-selected canonical scope.
    pub scope: &'a InstallScope,
    /// Exact target platform.
    pub platform: &'a TargetPlatform,
    /// Requested roots, each with its own constraints.
    pub roots: &'a [ModuleRequest],
    /// Exact artifact constraints for modules in the closure.
    pub pins: &'a [ArtifactIdentity],
}

impl ResolutionRequest<'_> {
    pub(crate) fn validate(self) -> Result<(), CatalogError> {
        if self.roots.is_empty() {
            return Err(CatalogError::new(
                CatalogErrorCode::ResolutionRequestInvalid,
                "resolution requires at least one requested module",
            ));
        }
        Ok(())
    }
}

/// A successful catalog resolution, ready to record as installation intent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resolution {
    lock: ResolutionLock,
    /// Host requirements that the selected releases state.
    hosts: Vec<VersionReq>,
    pub(crate) skipped: Vec<CatalogSourceId>,
}

impl Resolution {
    /// Returns the exact selected closure as a lock.
    #[must_use]
    pub fn into_lock(self) -> ResolutionLock {
        self.lock
    }

    /// Returns a stated requirement of a selected release that this `ix` version does not meet.
    #[must_use]
    #[implements("FR-188-AC-1")]
    pub fn unmet_host(&self, ix: &Version) -> Option<&VersionReq> {
        self.hosts.iter().find(|host| !host.matches(ix))
    }

    /// Returns the sources without a published index, which took no part in the selection.
    #[must_use]
    pub fn skipped(&self) -> &[CatalogSourceId] {
        &self.skipped
    }
}

#[derive(Clone, Copy)]
struct Candidate<'a> {
    source: &'a CatalogSourceId,
    entry: &'a CatalogEntry,
}

#[derive(Clone, Copy)]
struct Choice<'a> {
    candidate: Candidate<'a>,
    release: &'a CatalogRelease,
    artifact: &'a PlatformArtifact,
}

impl Choice<'_> {
    fn dependencies<'a>(
        &'a self,
        module: &'a ModuleId,
    ) -> impl Iterator<Item = &'a ModuleId> + Clone {
        self.release
            .dependencies
            .iter()
            .map(|item| &item.module)
            .chain(
                self.release
                    .members()
                    .map(|member| &member.module)
                    .filter(move |target| *target != module),
            )
    }

    fn has_member(self, member: &ContributionRef) -> bool {
        declares(&self.release.contributions, member)
    }
}

#[derive(Clone, Default)]
struct Requirements<'a> {
    versions: Vec<&'a VersionReq>,
    sources: BTreeSet<&'a CatalogSourceId>,
    members: BTreeSet<&'a ContributionRef>,
}

impl<'a> Requirements<'a> {
    fn add(&mut self, version: &'a VersionReq, source: Option<&'a CatalogSourceId>) {
        self.versions.push(version);
        self.sources.extend(source);
    }
}

type Constraints<'a> = BTreeMap<ModuleId, Requirements<'a>>;
type Selections<'a> = BTreeMap<ModuleId, Choice<'a>>;

struct Resolver<'a> {
    request: ResolutionRequest<'a>,
    catalog: BTreeMap<ModuleId, Vec<Candidate<'a>>>,
    pins: BTreeMap<&'a ModuleId, &'a ArtifactIdentity>,
    roots: Constraints<'a>,
}

#[implements("FR-085-AC-1", "FR-085-AC-2", "FR-085-AC-3", "FR-085-AC-4")]
pub(crate) fn resolve(
    request: ResolutionRequest<'_>,
    snapshots: &[Snapshot],
) -> Result<Resolution, CatalogError> {
    let mut resolver = Resolver {
        request,
        catalog: collect_candidates(snapshots),
        pins: collect_pins(request)?,
        roots: BTreeMap::new(),
    };
    resolver.roots = resolver.bind_roots()?;
    let mut remaining_choices = MAX_CHOICES;
    resolver.solve(&mut BTreeMap::new(), &mut remaining_choices)
}

impl<'a> Resolver<'a> {
    #[implements("FR-085-AC-2")]
    fn bind_roots(&self) -> Result<Constraints<'a>, CatalogError> {
        let mut requests: Vec<_> = self.request.roots.iter().collect();
        requests.sort_unstable_by(|left, right| {
            (&left.name, &left.publisher, &left.source).cmp(&(
                &right.name,
                &right.publisher,
                &right.source,
            ))
        });
        let mut roots = BTreeMap::<_, Requirements<'_>>::new();
        for root in requests {
            let module = self.root_identity(root)?;
            roots
                .entry(module)
                .or_default()
                .add(&root.version, root.source.as_ref());
        }
        Ok(roots)
    }

    fn root_identity(&self, root: &ModuleRequest) -> Result<ModuleId, CatalogError> {
        if let Some(publisher) = &root.publisher {
            return ModuleId::try_new(publisher.as_str(), root.name.as_str())
                .map_err(|_| oversized(&format_args!("{publisher}/{}", root.name)));
        }
        // No publisher fits beside a name that the shortest one cannot own.
        if ModuleId::try_new("a", root.name.as_str()).is_err() {
            return Err(oversized(&root.name));
        }
        let mut matches = self.catalog.iter().filter(|(module, candidates)| {
            module.name() == root.name.as_str()
                && root.source.as_ref().is_none_or(|source| {
                    candidates
                        .iter()
                        .any(|candidate| candidate.source == source)
                })
        });
        let Some((module, _)) = matches.next() else {
            return Err(module_error(
                CatalogErrorCode::ModuleMissing,
                "requested module has no matching catalog entry",
                &root.name,
            ));
        };
        if matches.next().is_some() {
            return Err(module_error(
                CatalogErrorCode::ModuleAmbiguous,
                "unqualified module name matches multiple publishers",
                &root.name,
            ));
        }
        Ok(module.clone())
    }

    fn constraints(&self, selected: &Selections<'a>) -> Constraints<'a> {
        let mut constraints = self.roots.clone();
        for choice in selected.values() {
            for dependency in &choice.release.dependencies {
                constraints
                    .entry(dependency.module.clone())
                    .or_default()
                    .add(&dependency.version, dependency.source.as_ref());
            }
            for member in choice.release.members() {
                constraints
                    .entry(member.module.clone())
                    .or_default()
                    .members
                    .insert(member);
            }
        }
        constraints
    }

    #[implements("FR-085-AC-3")]
    fn solve(
        &self,
        selected: &mut Selections<'a>,
        remaining_choices: &mut usize,
    ) -> Result<Resolution, CatalogError> {
        check_cycles(
            selected
                .iter()
                .map(|(module, choice)| (module, choice.dependencies(module))),
        )?;
        let Some((module, choices)) = self.next_choices(selected)? else {
            return self.lock(selected);
        };
        let mut first_failure = None;
        for choice in choices {
            *remaining_choices = remaining_choices
                .checked_sub(1)
                .ok_or_else(|| limit("resolution exceeded its candidate choice allowance"))?;
            selected.insert(module.clone(), choice);
            let result = self.solve(selected, remaining_choices);
            selected.remove(&module);
            match result {
                Ok(resolution) => return Ok(resolution),
                Err(error) if error.code() == CatalogErrorCode::ResolutionLimit => {
                    return Err(error);
                }
                Err(error) => first_failure = first_failure.or(Some(error)),
            }
        }
        Err(first_failure.unwrap_or_else(|| incompatible(&module)))
    }

    fn next_choices(
        &self,
        selected: &Selections<'a>,
    ) -> Result<Option<(ModuleId, Vec<Choice<'a>>)>, CatalogError> {
        let constraints = self.constraints(selected);
        if constraints.len() > MAX_LOCK_ARTIFACTS {
            return Err(limit("resolution exceeded its module allowance"));
        }
        let mut next = None;
        let mut ambiguous = None;
        for (module, requirements) in constraints {
            let selected = selected.get(&module);
            if next.is_some() && selected.is_none() {
                continue;
            }
            let Some(choices) = self.choices(&module, &requirements)? else {
                ambiguous = ambiguous.or(Some(module));
                continue;
            };
            if let Some(current) = selected {
                if !choices.iter().any(|choice| {
                    choice.candidate.source == current.candidate.source
                        && choice.candidate.entry.version() == current.candidate.entry.version()
                }) {
                    return Err(conflict(
                        &module,
                        "selected release does not satisfy the combined requirements",
                    ));
                }
            } else {
                next = Some((module, choices));
            }
        }
        if next.is_none()
            && let Some(module) = ambiguous
        {
            return Err(conflict(
                &module,
                "qualified module is listed by multiple sources",
            ));
        }
        Ok(next)
    }

    fn choices(
        &self,
        module: &ModuleId,
        requirements: &Requirements<'_>,
    ) -> Result<Option<Vec<Choice<'a>>>, CatalogError> {
        let pin = self.pins.get(module).copied();
        let mut sources = requirements.sources.clone();
        sources.extend(pin.map(|pin| &pin.source));
        if sources.len() > 1
            || pin.is_some_and(|pin| {
                pin.platform != *self.request.platform
                    || requirements
                        .versions
                        .iter()
                        .any(|version| !version.matches(&pin.version))
            })
        {
            return Err(conflict(
                module,
                "source restrictions, version requirements or artifact pin disagree",
            ));
        }
        let explicit_source = sources.first().copied();
        let candidates = self.catalog.get(module).ok_or_else(|| missing(module))?;
        let mut candidates = candidates
            .iter()
            .filter(|candidate| explicit_source.is_none_or(|source| candidate.source == source))
            .peekable();
        let Some(first) = candidates.peek().copied() else {
            return Err(if pin.is_some() {
                incompatible(module)
            } else {
                missing(module)
            });
        };
        let mut available = Vec::new();
        for candidate in candidates {
            if first.source != candidate.source {
                return Ok(None);
            }
            if let Some(choice) = self.on_platform(*candidate) {
                available.push(choice);
            }
        }
        matching_choices(module, requirements, pin, &available).map(Some)
    }

    fn on_platform(&self, candidate: Candidate<'a>) -> Option<Choice<'a>> {
        let release = candidate.entry.release()?;
        let pos = release
            .artifacts
            .binary_search_by(|item| item.platform.cmp(self.request.platform))
            .ok()?;
        Some(Choice {
            candidate,
            release,
            artifact: release.artifacts.get(pos)?,
        })
    }

    fn lock(&self, selected: &Selections<'a>) -> Result<Resolution, CatalogError> {
        let hosts = selected
            .values()
            .filter_map(|choice| choice.release.host.clone())
            .collect();
        let artifacts = selected
            .iter()
            .map(|(module, choice)| {
                let release = choice.release;
                let dependencies: BTreeSet<_> = choice.dependencies(module).collect();
                LockedArtifact {
                    artifact: ArtifactIdentity {
                        source: choice.candidate.source.clone(),
                        module: module.clone(),
                        version: choice.candidate.entry.version().clone(),
                        platform: choice.artifact.platform.clone(),
                        digest: choice.artifact.digest.clone(),
                    },
                    dependencies: dependencies.into_iter().cloned().collect(),
                    contributions: release.contributions.clone(),
                }
            })
            .collect();
        ResolutionLock::from_selection(
            self.request.scope,
            self.request.platform,
            self.roots.keys().cloned().collect(),
            artifacts,
        )
        .map(|lock| Resolution {
            lock,
            hosts,
            skipped: Vec::new(),
        })
    }
}

#[implements(
    "FR-072-AC-7",
    "FR-202-AC-4",
    "FR-203-AC-1",
    "FR-203-AC-3",
    "FR-203-AC-4"
)]
fn collect_candidates(snapshots: &[Snapshot]) -> BTreeMap<ModuleId, Vec<Candidate<'_>>> {
    let mut catalog = BTreeMap::<_, Vec<_>>::new();
    for snapshot in snapshots {
        for (publisher, entry) in snapshot.index.published_entries() {
            // An index rejects a release whose identity the module contract refuses.
            let Ok(module) = ModuleId::try_new(publisher.as_str(), entry.name().as_str()) else {
                continue;
            };
            if crate::withdrawal::withdrawn(&snapshot.index, &module, entry.version()) {
                continue;
            }
            catalog.entry(module).or_default().push(Candidate {
                source: snapshot.source_id(),
                entry,
            });
        }
    }
    for candidates in catalog.values_mut() {
        candidates.sort_unstable_by(|left, right| {
            left.source
                .cmp(right.source)
                .then_with(|| newest_first(left.entry.version(), right.entry.version()))
        });
    }
    catalog
}

fn collect_pins(
    request: ResolutionRequest<'_>,
) -> Result<BTreeMap<&ModuleId, &ArtifactIdentity>, CatalogError> {
    let mut pins = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    for pin in request.pins {
        if pins
            .insert(&pin.module, pin)
            .is_some_and(|previous| previous != pin)
        {
            conflicts.insert(&pin.module);
        }
    }
    if let Some(module) = conflicts.first() {
        return Err(conflict(module, "multiple exact pins disagree"));
    }
    Ok(pins)
}

#[implements("FR-085-AC-3", "FR-085-AC-4")]
fn matching_choices<'a>(
    module: &ModuleId,
    requirements: &Requirements<'_>,
    pin: Option<&ArtifactIdentity>,
    available: &[Choice<'a>],
) -> Result<Vec<Choice<'a>>, CatalogError> {
    let available = available.iter().copied().filter(|choice| {
        pin.is_none_or(|pin| {
            pin.version == *choice.candidate.entry.version() && pin.digest == choice.artifact.digest
        })
    });
    let matching: Vec<_> = available
        .clone()
        .filter(|choice| {
            requirements
                .versions
                .iter()
                .all(|range| range.matches(choice.candidate.entry.version()))
                && requirements
                    .members
                    .iter()
                    .all(|member| choice.has_member(member))
        })
        .collect();
    if !matching.is_empty() {
        return Ok(matching);
    }
    if available.clone().next().is_some()
        && requirements.versions.iter().all(|range| {
            available
                .clone()
                .any(|choice| range.matches(choice.candidate.entry.version()))
        })
        && requirements
            .members
            .iter()
            .all(|member| available.clone().any(|choice| choice.has_member(member)))
    {
        return Err(conflict(
            module,
            "version and contribution requirements have no candidate in common",
        ));
    }
    Err(incompatible(module))
}

fn module_error(
    code: CatalogErrorCode,
    message: &str,
    module: &impl std::fmt::Display,
) -> CatalogError {
    CatalogError::new(code, message).with_context("module", module.to_string())
}

fn oversized(module: &impl std::fmt::Display) -> CatalogError {
    module_error(
        CatalogErrorCode::ResolutionRequestInvalid,
        "requested module exceeds the storage namespace limit",
        module,
    )
}

fn conflict(module: &ModuleId, message: &str) -> CatalogError {
    module_error(CatalogErrorCode::ResolutionConflict, message, module)
}

fn missing(module: &ModuleId) -> CatalogError {
    module_error(
        CatalogErrorCode::ModuleMissing,
        "required module has no matching catalog entry",
        module,
    )
}

fn incompatible(module: &ModuleId) -> CatalogError {
    module_error(
        CatalogErrorCode::IncompatibleCandidate,
        "no release supplies the required platform, version, digest and contributions",
        module,
    )
}

fn limit(message: &str) -> CatalogError {
    CatalogError::new(CatalogErrorCode::ResolutionLimit, message)
}
