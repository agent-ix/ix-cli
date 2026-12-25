// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Generated catalogs checked against an exhaustive search (IT-006).

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use ix_marketplace::{
    ArtifactIdentity, CatalogEntry, CatalogErrorCode, CatalogIndex, CatalogRelease, CatalogSource,
    ContributionKind, DependencyRequirement, ModuleRequest, ResolutionLock,
};
use ix_module::manifest::ContributionKind as MemberKind;
use ix_trace_rs::trace;
use proptest::collection::{btree_map, btree_set, vec};
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::{RngSeed, TestCaseError, TestRunner};
use semver::{Version, VersionReq};

use super::{
    Fixture, artifact, declaration, digest, entry, id, member, pin, publisher_id, release, root,
    source_id,
};

const PUBLISHER: &str = "tools";
const SOURCES: [&str; 2] = ["one", "two"];
/// Ascending names, so an index is also a canonical position.
const MODULES: [&str; 4] = ["alpha", "beta", "delta", "gamma"];
/// Search order, newest first.
const VERSIONS: [&str; 5] = ["2.0.0", "2.0.0-rc.1", "1.1.0", "1.1.0+b.2", "1.0.0"];
const RANGES: [&str; 6] = ["*", "^1", "^2", ">=1.1.0", "=1.0.0", ">=2.0.0-rc.1"];

/// A fixed seed makes every run check the same cases.
fn runner(cases: u32) -> TestRunner {
    TestRunner::new(ProptestConfig {
        cases,
        rng_seed: RngSeed::Fixed(2359),
        failure_persistence: None,
        ..ProptestConfig::default()
    })
}

#[derive(Clone, Debug)]
struct Need {
    range: usize,
    source: Option<usize>,
}

#[derive(Clone, Debug)]
struct Release {
    supported: bool,
    /// Declares the command that a bundle of another module may name.
    extra: bool,
    dependencies: BTreeMap<usize, Need>,
    member: Option<usize>,
}

/// Releases of one module by source and version position.
type Listing = BTreeMap<(usize, usize), Release>;

#[derive(Clone, Debug)]
struct Pin {
    source: usize,
    version: usize,
    genuine: bool,
}

#[derive(Clone, Debug)]
struct Case {
    modules: Vec<Listing>,
    roots: Vec<(usize, Need)>,
    pins: BTreeMap<usize, Pin>,
}

fn need() -> impl Strategy<Value = Need> {
    (
        prop_oneof![8 => Just(0), 3 => 1..RANGES.len()],
        prop_oneof![5 => Just(None), 1 => (0..SOURCES.len()).prop_map(Some)],
    )
        .prop_map(|(range, source)| Need { range, source })
}

fn listing(module: usize) -> impl Strategy<Value = Listing> {
    let others = (0..MODULES.len()).filter(move |other| *other != module);
    let others = select(others.collect::<Vec<_>>());
    let release = (
        prop::bool::weighted(0.95),
        prop::bool::weighted(0.8),
        btree_map(others.clone(), need(), 0..=2),
        option::weighted(0.2, others),
    )
        .prop_map(|(supported, extra, dependencies, member)| Release {
            supported,
            extra,
            dependencies,
            member,
        })
        .boxed();
    // Most modules have one source, because two need an explicit restriction.
    let sources = prop_oneof![
        4 => Just(vec![0]),
        4 => Just(vec![1]),
        2 => Just(vec![0, 1]),
    ];
    sources.prop_flat_map(move |sources| {
        btree_map((select(sources), 0..VERSIONS.len()), release.clone(), 1..=3)
    })
}

fn case() -> impl Strategy<Value = Case> {
    let modules: Vec<_> = (0..MODULES.len()).map(listing).collect();
    let pin = (0..SOURCES.len(), 0..VERSIONS.len(), any::<bool>()).prop_map(
        |(source, version, genuine)| Pin {
            source,
            version,
            genuine,
        },
    );
    (
        modules,
        vec((0..MODULES.len(), need()), 1..=2),
        prop_oneof![
            4 => Just(BTreeMap::new()),
            1 => btree_map(0..MODULES.len(), pin, 1),
        ],
    )
        .prop_map(|(modules, roots, pins)| Case {
            modules,
            roots,
            pins,
        })
}

fn digit(source: usize, version: usize) -> char {
    char::from_digit(
        u32::try_from(source * VERSIONS.len() + version).unwrap(),
        16,
    )
    .unwrap()
}

impl Need {
    fn range(&self) -> VersionReq {
        RANGES[self.range].parse().unwrap()
    }
}

impl Case {
    fn catalogs(&self, f: &Fixture, reversed: bool) -> Vec<CatalogSource> {
        let mut catalogs: Vec<_> = (0..SOURCES.len())
            .map(|source| {
                let mut entries: Vec<_> = self
                    .modules
                    .iter()
                    .zip(MODULES)
                    .flat_map(|(listing, name)| {
                        listing.iter().filter(|((from, _), _)| *from == source).map(
                            move |((_, version), release)| {
                                published(name, source, *version, release, reversed)
                            },
                        )
                    })
                    .collect();
                if reversed {
                    entries.reverse();
                }
                f.catalog(SOURCES[source], PUBLISHER, entries)
            })
            .collect();
        if reversed {
            catalogs.reverse();
        }
        catalogs
    }

    fn requests(&self, reversed: bool) -> Vec<ModuleRequest> {
        let mut roots: Vec<_> = self
            .roots
            .iter()
            .enumerate()
            .map(|(position, (module, need))| {
                // Both selector forms name the same module of the only publisher.
                let publisher = (position % 2 == 0).then_some(PUBLISHER);
                ModuleRequest {
                    source: need.source.map(|source| source_id(SOURCES[source])),
                    ..root(publisher, MODULES[*module], RANGES[need.range])
                }
            })
            .collect();
        if reversed {
            roots.reverse();
        }
        roots
    }

    fn pins(&self) -> Vec<ArtifactIdentity> {
        self.pins
            .iter()
            .map(|(module, item)| {
                let digit = if item.genuine {
                    digit(item.source, item.version)
                } else {
                    'f'
                };
                pin(
                    SOURCES[item.source],
                    PUBLISHER,
                    MODULES[*module],
                    VERSIONS[item.version],
                    digit,
                )
            })
            .collect()
    }
}

fn published(
    name: &str,
    source: usize,
    version: usize,
    item: &Release,
    reversed: bool,
) -> CatalogEntry {
    let dependencies = item.dependencies.iter().map(|(module, need)| {
        let source = need.source.map(|source| source_id(SOURCES[source]));
        DependencyRequirement {
            module: id(PUBLISHER, MODULES[*module]),
            version: need.range(),
            source,
        }
    });
    let mut metadata: CatalogRelease = release(dependencies.collect());
    let target = if item.supported {
        "linux/x86_64"
    } else {
        "linux/aarch64"
    };
    metadata.artifacts = vec![artifact(target, digit(source, version))];
    if item.extra {
        metadata
            .contributions
            .push(declaration(ContributionKind::Command, "extra"));
    }
    if let Some(target) = item.member {
        let mut bundle = declaration(ContributionKind::Bundle, "all");
        bundle.members = vec![member(
            id(PUBLISHER, MODULES[target]),
            MemberKind::Command,
            "extra",
        )];
        metadata.contributions.push(bundle);
    }
    if reversed {
        metadata.dependencies.reverse();
        metadata.contributions.reverse();
    }
    entry(name, VERSIONS[version], metadata)
}

/// One release choice for each selected module, as (source, version) positions.
type Selection = BTreeMap<usize, (usize, usize)>;

/// The incoming requirements of one module.
#[derive(Default)]
struct Incoming<'a> {
    needs: Vec<&'a Need>,
    extra: bool,
}

/// The documented selection rules, written as a check of one complete selection.
struct Rules<'a>(&'a Case);

impl Rules<'_> {
    fn release(&self, module: usize, choice: (usize, usize)) -> &Release {
        &self.0.modules[module][&choice]
    }

    fn incoming(&self, selection: &Selection) -> BTreeMap<usize, Incoming<'_>> {
        let mut incoming = BTreeMap::<_, Incoming<'_>>::new();
        for (module, need) in &self.0.roots {
            incoming.entry(*module).or_default().needs.push(need);
        }
        for (module, choice) in selection {
            let release = self.release(*module, *choice);
            for (target, need) in &release.dependencies {
                incoming.entry(*target).or_default().needs.push(need);
            }
            if let Some(target) = release.member {
                incoming.entry(target).or_default().extra = true;
            }
        }
        incoming
    }

    /// The single source that may supply a module, if the requirements determine one.
    fn source(&self, module: usize, incoming: &Incoming<'_>) -> Option<usize> {
        let mut explicit: BTreeSet<_> = incoming.needs.iter().filter_map(|n| n.source).collect();
        explicit.extend(self.0.pins.get(&module).map(|pin| pin.source));
        if explicit.is_empty() {
            explicit = self.0.modules[module]
                .keys()
                .map(|(from, _)| *from)
                .collect();
        }
        let only = explicit.pop_first()?;
        explicit.is_empty().then_some(only)
    }

    fn admits(&self, selection: &Selection) -> bool {
        let incoming = self.incoming(selection);
        incoming.keys().eq(selection.keys())
            && incoming.iter().all(|(module, incoming)| {
                let choice = selection[module];
                let release = self.release(*module, choice);
                let version: Version = VERSIONS[choice.1].parse().unwrap();
                release.supported
                    && (release.extra || !incoming.extra)
                    && self.source(*module, incoming) == Some(choice.0)
                    && incoming.needs.iter().all(|n| n.range().matches(&version))
                    && self
                        .0
                        .pins
                        .get(module)
                        .is_none_or(|pin| pin.genuine && pin.version == choice.1)
            })
            && self.acyclic(selection)
    }

    fn acyclic(&self, selection: &Selection) -> bool {
        let mut left = selection.clone();
        while !left.is_empty() {
            let leaf = left.iter().find(|(module, choice)| {
                let release = self.release(**module, **choice);
                let mut targets = release.dependencies.keys().chain(&release.member);
                targets.all(|target| !left.contains_key(target))
            });
            let Some(leaf) = leaf.map(|(module, _)| *module) else {
                return false;
            };
            left.remove(&leaf);
        }
        true
    }

    /// Every admissible complete selection.
    fn solutions(&self) -> Vec<Selection> {
        let mut selections = vec![Selection::new()];
        for (module, listing) in self.0.modules.iter().enumerate() {
            let chosen: Vec<_> = selections
                .iter()
                .flat_map(|selection| {
                    listing.keys().map(move |choice| {
                        let mut next = selection.clone();
                        next.insert(module, *choice);
                        next
                    })
                })
                .collect();
            selections.extend(chosen);
        }
        selections.retain(|selection| self.admits(selection));
        selections
    }

    /// The admissible selection that the canonical search order reaches first.
    fn expected(&self) -> Option<Selection> {
        let mut solutions = self.solutions();
        let mut selected = Selection::new();
        while !solutions.is_empty() {
            let next = self
                .incoming(&selected)
                .into_iter()
                .find(|(module, incoming)| {
                    !selected.contains_key(module) && self.source(*module, incoming).is_some()
                });
            let Some((module, _)) = next else {
                return Some(selected);
            };
            let newest =
                solutions
                    .iter()
                    .map(|solution| solution[&module])
                    .min_by(|left, right| {
                        let version = |item: &(usize, usize)| VERSIONS[item.1].parse().unwrap();
                        newest_first(&version(left), &version(right))
                    })?;
            solutions.retain(|solution| solution[&module] == newest);
            selected.insert(module, newest);
        }
        None
    }
}

/// Descending `SemVer` precedence, then ascending build metadata.
fn newest_first(left: &Version, right: &Version) -> Ordering {
    let numbers = |version: &Version| (version.major, version.minor, version.patch);
    numbers(right)
        .cmp(&numbers(left))
        .then_with(|| match (left.pre.is_empty(), right.pre.is_empty()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => identifiers(&right.pre, &left.pre),
        })
        .then_with(|| identifiers(&left.build, &right.build))
}

/// Compares dotted identifiers. Numbers precede text and a prefix precedes its extension.
fn identifiers(left: &str, right: &str) -> Ordering {
    /// Numeric value and width, or text.
    #[derive(Eq, Ord, PartialEq, PartialOrd)]
    enum Part<'a> {
        Number(u64, usize),
        Text(&'a str),
    }
    fn split(value: &str) -> Vec<Part<'_>> {
        value
            .split('.')
            .filter(|part| !part.is_empty())
            .map(|part| match part.parse() {
                Ok(number) => Part::Number(number, part.len()),
                Err(_) => Part::Text(part),
            })
            .collect()
    }
    split(left).cmp(&split(right))
}

fn selection(lock: &ResolutionLock) -> Selection {
    lock.artifacts()
        .iter()
        .map(|item| {
            let identity = item.identity();
            let position = |list: &[&str], value: &str| {
                list.iter()
                    .position(|candidate| *candidate == value)
                    .unwrap()
            };
            let source = position(&SOURCES, identity.source.as_str());
            let version = position(&VERSIONS, &identity.version.to_string());
            assert_eq!(identity.digest, digest(digit(source, version)));
            let module = position(&MODULES, identity.module.name());
            (module, (source, version))
        })
        .collect()
}

#[test]
#[trace(
    "FR-085-AC-1",
    "FR-085-AC-2",
    "FR-085-AC-3",
    "FR-085-AC-4",
    "FR-061-AC-1"
)]
fn resolution_equals_an_exhaustive_search_and_ignores_input_order() {
    let solved = Cell::new(0);
    let older = Cell::new(0);
    let refused = Cell::new(BTreeMap::<&str, u32>::new());
    runner(512)
        .run(&case(), |case| {
            let f = Fixture::new();
            let resolve = |reversed| {
                f.resolve(
                    &case.catalogs(&f, reversed),
                    &case.requests(reversed),
                    &case.pins(),
                )
            };
            let result = resolve(false);
            let permuted = resolve(true);
            match (Rules(&case).expected(), result) {
                (Some(expected), Ok(lock)) => {
                    prop_assert_eq!(selection(&lock), expected.clone());
                    let bytes = lock.encode().unwrap();
                    let permuted = permuted.map(|lock| lock.encode().unwrap());
                    prop_assert_eq!(permuted.ok(), Some(bytes.clone()));
                    prop_assert_eq!(ResolutionLock::decode(&bytes, &f.scope).unwrap(), lock);
                    solved.set(solved.get() + 1);
                    let passed_over = expected.iter().any(|(module, choice)| {
                        let listed = case.modules[*module].keys();
                        listed.filter(|item| item.0 == choice.0).min() != Some(choice)
                    });
                    older.set(older.get() + u32::from(passed_over));
                }
                (None, Err(error)) => {
                    prop_assert!(
                        matches!(
                            error.code(),
                            CatalogErrorCode::ResolutionConflict
                                | CatalogErrorCode::ModuleMissing
                                | CatalogErrorCode::IncompatibleCandidate
                                | CatalogErrorCode::DependencyCycle
                        ),
                        "{error:?}"
                    );
                    let permuted = permuted.expect_err("the permutation must also be refused");
                    prop_assert_eq!(format!("{permuted:?}"), format!("{error:?}"));
                    let mut codes = refused.take();
                    *codes.entry(error.code().as_str()).or_default() += 1;
                    refused.set(codes);
                }
                (expected, result) => {
                    return Err(TestCaseError::fail(format!(
                        "expected {expected:?}, resolved {result:?}"
                    )));
                }
            }
            Ok(())
        })
        .unwrap();
    // The generator must reach acceptance, backtracking and each refusal.
    let refused = refused.into_inner();
    assert!(solved.get() >= 100, "{solved:?} {refused:?}");
    assert!(older.get() >= 30, "{older:?} of {solved:?}");
    for code in [
        "resolution_conflict",
        "module_missing",
        "incompatible_candidate",
        "dependency_cycle",
    ] {
        assert!(
            refused.get(code).is_some_and(|count| *count > 0),
            "{refused:?}"
        );
    }
}

fn dotted(parts: &'static [&'static str]) -> impl Strategy<Value = String> {
    vec(select(parts), 0..=3).prop_map(|parts| parts.join("."))
}

fn version() -> impl Strategy<Value = String> {
    (
        0..=1_u8,
        0..=1_u8,
        dotted(&["0", "2", "10", "a", "B", "a-1"]),
        dotted(&["0", "00", "2", "02", "002", "10", "a", "B", "a-1"]),
    )
        .prop_map(|(major, minor, pre, build)| {
            let pre = if pre.is_empty() {
                pre
            } else {
                format!("-{pre}")
            };
            let build = if build.is_empty() {
                build
            } else {
                format!("+{build}")
            };
            format!("{major}.{minor}.0{pre}{build}")
        })
}

#[test]
#[trace("FR-085-AC-1", "FR-084-AC-1")]
fn catalog_versions_follow_one_total_order() {
    runner(1024)
        .run(&btree_set(version(), 2..=12), |versions| {
            let index = |versions: &mut dyn Iterator<Item = &String>| {
                let entries = versions
                    .map(|version| entry("tool", version, release(Vec::new())))
                    .collect();
                let index = CatalogIndex::try_new(publisher_id(PUBLISHER), entries).unwrap();
                let order = index.entries().iter().map(|item| item.version().clone());
                order.collect::<Vec<_>>()
            };
            let order = index(&mut versions.iter());
            prop_assert_eq!(&index(&mut versions.iter().rev()), &order);
            prop_assert_eq!(order.len(), versions.len());
            for (position, newer) in order.iter().enumerate() {
                for older in &order[position + 1..] {
                    prop_assert_eq!(
                        newest_first(newer, older),
                        Ordering::Less,
                        "{} {}",
                        newer,
                        older
                    );
                }
            }
            Ok(())
        })
        .unwrap();
}
