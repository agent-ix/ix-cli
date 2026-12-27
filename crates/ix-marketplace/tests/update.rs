// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Module standings, update planning and pins against real local catalog files (FR-188).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::collections::BTreeSet;
use std::fs;

use ix_marketplace::lifecycle::{
    ModuleListing, ModulePins, ModuleStanding, ModuleStatus, ModuleUpdate, UpdatePlanning,
    UpdateSelection, held_for, plan_update, standings,
};
use ix_marketplace::{
    ArtifactDigest, ArtifactIdentity, CatalogCache, CatalogEntry, CatalogError, CatalogIndex,
    CatalogRelease, CatalogSource, CatalogSourceId, ContributionDeclaration, ContributionKey,
    ContributionKind, ContributionName, DependencyRequirement, InstallScope, LocalCatalogPath,
    Marketplace, ModuleId, ModuleName, ModuleRequest, NativeFetcher, PlatformArtifact, PublisherId,
    ResolutionLock, ResolutionRequest, SearchMode, SourceLocation, TargetPlatform, write_index,
};
use ix_trace_rs::trace;
use serde_json::json;
use tempfile::{TempDir, tempdir};

fn platform() -> TargetPlatform {
    TargetPlatform::try_new("linux/x86_64").unwrap()
}

fn id(name: &str) -> ModuleId {
    ModuleId::try_new("tools", name).unwrap()
}

fn digest() -> ArtifactDigest {
    ArtifactDigest::try_new(&format!("sha256:{}", "a".repeat(64))).unwrap()
}

fn entry(name: &str, version: &str, dependencies: &[(&str, &str)]) -> CatalogEntry {
    let release = CatalogRelease {
        host: None,
        packages: None,
        artifacts: vec![PlatformArtifact {
            platform: platform(),
            digest: digest(),
            location: None,
        }],
        dependencies: dependencies
            .iter()
            .map(|(name, range)| DependencyRequirement {
                module: id(name),
                version: range.parse().unwrap(),
                source: None,
            })
            .collect(),
        contributions: vec![ContributionDeclaration {
            key: ContributionKey {
                kind: ContributionKind::Command,
                name: ContributionName::try_new("run").unwrap(),
            },
            members: Vec::new(),
        }],
    };
    CatalogEntry::new(
        ModuleName::try_new(name).unwrap(),
        version.parse().unwrap(),
        vec![ContributionKind::Command],
    )
    .with_release(release)
}

struct Fixture {
    temp: TempDir,
    scope: InstallScope,
    source: CatalogSource,
}

impl Fixture {
    /// `alpha` and `beta` have newer versions, and so does the bundle with its member.
    fn new() -> Self {
        Self::listing(vec![
            entry("alpha", "1.0.0", &[]),
            entry("alpha", "1.1.0", &[]),
            entry("beta", "1.0.0", &[]),
            entry("beta", "1.1.0", &[]),
            entry("bundle", "1.0.0", &[("member", "=1.0.0")]),
            entry("bundle", "2.0.0", &[("member", "=2.0.0")]),
            entry("member", "1.0.0", &[]),
            entry("member", "2.0.0", &[]),
        ])
    }

    fn listing(entries: Vec<CatalogEntry>) -> Self {
        let temp = tempdir().unwrap();
        let state = temp.path().join("state");
        let catalog = temp.path().join("catalog");
        fs::create_dir(&state).unwrap();
        fs::create_dir(&catalog).unwrap();
        let publisher = PublisherId::try_new("tools").unwrap();
        write_index(
            &catalog,
            &CatalogIndex::try_new(publisher.clone(), entries).unwrap(),
        )
        .unwrap();
        let source = CatalogSource::new(
            CatalogSourceId::try_new("local").unwrap(),
            publisher,
            SourceLocation::Local {
                path: LocalCatalogPath::try_new(&catalog.join("ix-index.json")).unwrap(),
            },
        );
        Self {
            scope: InstallScope::user(&state).unwrap(),
            source,
            temp,
        }
    }

    fn resolve(
        &self,
        roots: &[ModuleRequest],
        pins: &[ArtifactIdentity],
    ) -> Result<ResolutionLock, CatalogError> {
        Marketplace::try_new(
            [self.source.clone()],
            CatalogCache::new(self.temp.path().join("cache")),
            NativeFetcher::new(),
        )
        .unwrap()
        .resolve(
            ResolutionRequest {
                scope: &self.scope,
                platform: &platform(),
                roots,
                pins,
            },
            SearchMode::Refresh,
            2,
        )
        .map(ix_marketplace::Resolution::into_lock)
    }

    /// Every module installed at 1.0.0 and active.
    fn statuses(&self, pinned: &[&str]) -> Vec<ModuleStatus> {
        self.statuses_of(&["alpha", "beta", "bundle", "member", "linked"], pinned)
    }

    /// The named modules installed at 1.0.0 and active.
    fn statuses_of(&self, names: &[&str], pinned: &[&str]) -> Vec<ModuleStatus> {
        let needs = |name| if name == "bundle" { "member" } else { "" };
        let rows: Vec<_> = names.iter().map(|name| (*name, needs(*name))).collect();
        self.statuses_needing(&rows, pinned)
    }

    /// Modules installed at 1.0.0 and active, each with the modules that its receipt needs.
    fn statuses_needing(&self, modules: &[(&str, &str)], pinned: &[&str]) -> Vec<ModuleStatus> {
        let rows: Vec<_> = modules
            .iter()
            .copied()
            .zip(0_u32..)
            .map(|((name, needs), index)| {
                let serial = json!({"scope": vec![0_u8; 32], "generation": 1, "index": index});
                ModuleListing {
                    state: ix_marketplace::lifecycle::ReceiptState::Active,
                    reason: None,
                    assignments: Vec::new(),
                    publisher: id(name).publisher().to_owned(),
                    party: ix_marketplace::ModuleOrigin::Community,
                    review: None,
                    artifact: ArtifactIdentity {
                        source: self.source.id().clone(),
                        module: id(name),
                        version: "1.0.0".parse().unwrap(),
                        platform: platform(),
                        digest: digest(),
                    },
                    receipt: serde_json::from_value(serial.clone()).unwrap(),
                    activation: Some(serde_json::from_value(serial).unwrap()),
                    ineligible: None,
                    dependencies: needs.split_whitespace().map(id).collect(),
                }
            })
            .collect();
        let pins: BTreeSet<_> = pinned.iter().map(|name| id(name)).collect();
        standings(&rows, &pins, &|roots, held| self.resolve(roots, held)).unwrap()
    }

    fn plan(&self, statuses: &[ModuleStatus], selection: &UpdateSelection) -> ModuleUpdate {
        match self.plan_holding(statuses, &BTreeSet::new(), selection) {
            UpdatePlanning::Ready(update) => *update,
            UpdatePlanning::NothingToMove => panic!("expected a move"),
        }
    }

    fn plan_holding(
        &self,
        statuses: &[ModuleStatus],
        held: &BTreeSet<ModuleId>,
        selection: &UpdateSelection,
    ) -> UpdatePlanning {
        plan_update(statuses, held, selection, &|roots, pins| {
            self.resolve(roots, pins)
        })
        .unwrap()
    }
}

fn moves(update: &ModuleUpdate) -> Vec<(String, String)> {
    update
        .moves
        .iter()
        .map(|change| (change.module.name().to_owned(), change.to.to_string()))
        .collect()
}

fn expected(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(name, version)| ((*name).to_owned(), (*version).to_owned()))
        .collect()
}

#[trace("FR-188-AC-1")]
#[test]
fn each_active_module_has_one_standing() {
    let statuses = Fixture::new().statuses(&["beta"]);
    let actual: Vec<_> = statuses.iter().map(|status| &status.standing).collect();
    let behind = |version: &str| ModuleStanding::Behind {
        available: version.parse().unwrap(),
        needs_host: None,
    };
    assert_eq!(
        actual,
        [
            &behind("1.1.0"),
            &ModuleStanding::Pinned,
            &behind("2.0.0"),
            &behind("2.0.0"),
            &ModuleStanding::Unlisted,
        ]
    );
}

#[trace("FR-188-AC-8")]
#[test]
fn a_version_that_another_active_module_excludes_is_not_behind() {
    let fixture = Fixture::listing(vec![
        entry("alpha", "1.0.0", &[]),
        entry("alpha", "1.1.0", &[]),
        entry("bundle", "1.0.0", &[("member", "=1.0.0")]),
        entry("member", "1.0.0", &[]),
        entry("member", "2.0.0", &[]),
    ]);
    let behind = ModuleStanding::Behind {
        available: "1.1.0".parse().unwrap(),
        needs_host: None,
    };
    let of = |names: &[&str], pinned: &[&str]| -> Vec<_> {
        fixture
            .statuses_of(names, pinned)
            .into_iter()
            .map(|status| status.standing)
            .collect()
    };
    let current = ModuleStanding::Current;
    assert_eq!(
        of(&["alpha", "bundle", "member"], &[]),
        [behind.clone(), current.clone(), current.clone()]
    );
    // A pinned bundle limits its member in the same way.
    assert_eq!(
        of(&["alpha", "bundle", "member"], &["bundle"]),
        [behind.clone(), ModuleStanding::Pinned, current]
    );
    // Without the bundle the newer member is selectable.
    let newer = ModuleStanding::Behind {
        available: "2.0.0".parse().unwrap(),
        needs_host: None,
    };
    assert_eq!(of(&["alpha", "member"], &[]), [behind, newer]);
}

#[trace("FR-188-AC-4")]
#[test]
fn a_pinned_module_that_no_source_lists_does_not_stop_the_others() {
    let fixture = Fixture::new();
    let statuses = fixture.statuses(&["linked"]);
    let linked = statuses.last().unwrap();
    assert_eq!(linked.standing, ModuleStanding::Pinned);
    let update = fixture.plan(&statuses, &UpdateSelection::All);
    assert_eq!(
        moves(&update),
        expected(&[
            ("alpha", "1.1.0"),
            ("beta", "1.1.0"),
            ("bundle", "2.0.0"),
            ("member", "2.0.0"),
        ])
    );
    assert_eq!(update.pinned, std::slice::from_ref(&linked.installed));
}

/// `app` needs `user`, which needs `lib` and `base`. The installed `lib` 1.0.0 is not listed.
const NEEDS: [(&str, &str); 6] = [
    ("app", "user"),
    ("base", ""),
    ("lib", ""),
    ("other", "base"),
    ("solo", ""),
    ("user", "base lib"),
];

fn with_dependants(lib: &str) -> Fixture {
    let mut entries = vec![entry("lib", lib, &[])];
    for version in ["1.0.0", "1.1.0"] {
        entries.extend([
            entry("app", version, &[("user", "*")]),
            entry("base", version, &[]),
            entry("other", version, &[("base", "*")]),
            entry("solo", version, &[]),
            entry("user", version, &[("base", "*"), ("lib", "*")]),
        ]);
    }
    Fixture::listing(entries)
}

#[trace("FR-188-AC-4")]
#[test]
fn modules_around_an_unlisted_module_stay_and_the_others_move() {
    // A pinned withdrawn version, and a linked version that is newer than each listed one.
    for (lib, pinned) in [("1.1.0", &["lib"][..]), ("0.9.0", &[])] {
        let fixture = with_dependants(lib);
        let statuses = fixture.statuses_needing(&NEEDS, pinned);
        let behind: Vec<_> = statuses
            .iter()
            .filter(|status| matches!(status.standing, ModuleStanding::Behind { .. }))
            .map(|status| status.installed.module.name())
            .collect();
        assert_eq!(behind, ["other", "solo"], "{lib}");

        let all = fixture.plan(&statuses, &UpdateSelection::All);
        assert_eq!(
            moves(&all),
            expected(&[("other", "1.1.0"), ("solo", "1.1.0")])
        );
        let locked: Vec<_> = all
            .lock
            .artifacts()
            .iter()
            .map(|node| node.identity().module.name())
            .collect();
        assert_eq!(locked, ["base", "other", "solo"], "{lib}");

        let solo = fixture.plan(&statuses, &UpdateSelection::One(id("solo")));
        assert_eq!(moves(&solo), expected(&[("solo", "1.1.0")]));
        assert_eq!(
            fixture.plan_holding(
                &statuses,
                &BTreeSet::new(),
                &UpdateSelection::One(id("user"))
            ),
            UpdatePlanning::NothingToMove
        );
    }
}

#[trace("FR-188-AC-4", "FR-188-AC-5")]
#[test]
fn a_withdrawn_version_that_stays_in_place_does_not_stop_the_others() {
    let fixture = with_dependants("1.1.0");
    let statuses = fixture.statuses_needing(&NEEDS, &[]);
    // A named update keeps the other modules at their versions.
    let solo = fixture.plan(&statuses, &UpdateSelection::One(id("solo")));
    assert_eq!(moves(&solo), expected(&[("solo", "1.1.0")]));
    // The newer version needs a newer host.
    let held = BTreeSet::from([id("lib")]);
    let UpdatePlanning::Ready(update) =
        fixture.plan_holding(&statuses, &held, &UpdateSelection::All)
    else {
        panic!("expected a move");
    };
    assert_eq!(
        moves(&update),
        expected(&[("other", "1.1.0"), ("solo", "1.1.0")])
    );
    // Without a hold, all modules move together.
    let all = fixture.plan(&statuses, &UpdateSelection::All);
    assert_eq!(moves(&all).len(), NEEDS.len());
}

#[trace("FR-188-AC-2", "FR-188-AC-4")]
#[test]
fn one_lock_moves_modules_and_a_bundle_and_holds_a_pin() {
    let fixture = Fixture::new();
    let update = fixture.plan(&fixture.statuses(&["beta"]), &UpdateSelection::All);
    assert_eq!(
        moves(&update),
        expected(&[("alpha", "1.1.0"), ("bundle", "2.0.0"), ("member", "2.0.0")])
    );
    assert_eq!(update.pinned.len(), 1);
    assert_eq!(update.pinned[0].module, id("beta"));
}

#[trace("FR-188-AC-2")]
#[test]
fn a_named_update_moves_only_its_own_closure() {
    let fixture = Fixture::new();
    let statuses = fixture.statuses(&[]);
    let alpha = fixture.plan(&statuses, &UpdateSelection::One(id("alpha")));
    assert_eq!(moves(&alpha), expected(&[("alpha", "1.1.0")]));
    let bundle = fixture.plan(&statuses, &UpdateSelection::One(id("bundle")));
    assert_eq!(
        moves(&bundle),
        expected(&[("bundle", "2.0.0"), ("member", "2.0.0")])
    );
}

#[trace("FR-188-AC-4")]
#[test]
fn pins_belong_to_one_scope_and_can_be_removed() {
    let fixture = Fixture::new();
    let project = fixture.temp.path().join("project");
    fs::create_dir(&project).unwrap();
    let state = fixture.scope.state_root();
    let user = ModulePins::new(&fixture.scope);
    let other = ModulePins::new(&InstallScope::project(state, &project).unwrap());
    user.set(id("alpha"), true).unwrap();
    assert_eq!(user.read().unwrap(), BTreeSet::from([id("alpha")]));
    assert_eq!(other.read().unwrap(), BTreeSet::new());
    user.set(id("alpha"), false).unwrap();
    assert_eq!(user.read().unwrap(), BTreeSet::new());
}

#[trace("FR-188-AC-5")]
#[test]
fn a_refused_version_holds_its_module_and_what_needs_it() {
    let fixture = Fixture::new();
    let statuses = fixture.statuses(&[]);
    let first = fixture.plan(&statuses, &UpdateSelection::All);
    let held = held_for(&id("member"), &first.lock, &statuses);
    assert_eq!(held, BTreeSet::from([id("member")]));
    let UpdatePlanning::Ready(second) =
        fixture.plan_holding(&statuses, &held, &UpdateSelection::All)
    else {
        panic!("the other modules move");
    };
    // The newer bundle needs the held member, so the resolver keeps the installed bundle.
    assert_eq!(
        moves(&second),
        expected(&[("alpha", "1.1.0"), ("beta", "1.1.0")])
    );
    assert_eq!(second.pinned.len(), 0);

    let all: BTreeSet<_> = statuses
        .iter()
        .map(|status| status.installed.module.clone())
        .collect();
    assert_eq!(
        fixture.plan_holding(&statuses, &all, &UpdateSelection::All),
        UpdatePlanning::NothingToMove
    );

    // A refused dependency that is not installed holds the modules that need it.
    let without_member: Vec<_> = statuses
        .iter()
        .filter(|status| status.installed.module != id("member"))
        .cloned()
        .collect();
    assert_eq!(
        held_for(&id("member"), &first.lock, &without_member),
        BTreeSet::from([id("bundle")])
    );
}

#[trace("FR-188-AC-7")]
#[test]
fn concurrent_pins_are_both_kept() {
    let fixture = Fixture::new();
    let names = ["alpha", "beta", "bundle", "member"];
    let start = std::sync::Barrier::new(names.len());
    std::thread::scope(|scope| {
        for name in names {
            let (fixture, start) = (&fixture, &start);
            scope.spawn(move || {
                let pins = ModulePins::new(&fixture.scope);
                start.wait();
                pins.set(id(name), true).unwrap();
            });
        }
    });
    assert_eq!(
        ModulePins::new(&fixture.scope).read().unwrap(),
        names.into_iter().map(id).collect()
    );
}
