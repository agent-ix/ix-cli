// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Rollback refusals and generated operation sequences on real storage (IT-006).

#![allow(clippy::indexing_slicing)]

use std::fs;
#[cfg(feature = "catalog-writer-draft")]
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
};

use ix_marketplace::lifecycle::{CommitPhase, LifecycleCode, ReceiptAction, Uninterrupted};
#[cfg(feature = "catalog-writer-draft")]
use ix_marketplace::lifecycle::{
    ContributionBinding, LifecycleError, Publication, ReceiptId, TrustId,
};
use ix_trace_rs::trace;
#[cfg(feature = "catalog-writer-draft")]
use proptest::prelude::*;
#[cfg(feature = "catalog-writer-draft")]
use proptest::test_runner::{RngSeed, TestCaseError, TestRunner};
#[cfg(feature = "catalog-writer-draft")]
use serde_json::Value;
use serde_json::json;

use super::fixture::{Fixture, Manifest, receipt_action};
#[cfg(feature = "catalog-writer-draft")]
use super::fixture::{Package, add};
use super::recovery_link::LinkRelease;

#[test]
#[trace("FR-062-AC-5")]
fn the_first_of_every_combination_of_refusals_decides_a_rollback() {
    // Each condition may hold with any set of the others. The order is normative.
    let conditions = [
        LifecycleCode::ReceiptMissing,
        LifecycleCode::TrustDenied,
        LifecycleCode::ArtifactMismatch,
        LifecycleCode::IncompatibleCandidate,
        LifecycleCode::ActivationRejected,
    ];
    for combination in 0_u32..1 << conditions.len() {
        let holds = |code: LifecycleCode| {
            let position = conditions.iter().position(|item| *item == code).unwrap();
            combination & (1 << position) != 0
        };
        let fixture = Fixture::new();
        let installer = fixture.installer();
        let tool = LinkRelease::publish(&fixture, "tool", "1.0.0", Manifest::command("tool"));
        let retained = tool
            .install(&installer, &fixture.catalog, false, &Uninterrupted)
            .unwrap();
        let mut selected = retained.receipts;
        if holds(LifecycleCode::ArtifactMismatch) {
            fs::remove_file(fixture.installed_manifest()).unwrap();
        }
        if holds(LifecycleCode::ActivationRejected) {
            // Different bytes, so that this install cannot replace damaged content.
            let contributions = json!([
                {"key":{"kind":"command","name":"rival"},"members":[]},
                {"key":{"kind":"command","name":"tool"},"members":[]},
            ]);
            let rival = LinkRelease::publish(
                &fixture,
                "rival",
                "1.0.0",
                Manifest::declaring(contributions),
            );
            rival
                .install(&installer, &fixture.catalog, true, &Uninterrupted)
                .unwrap();
        }
        if holds(LifecycleCode::ReceiptMissing) {
            let absent =
                LinkRelease::publish(&fixture, "absent", "1.0.0", Manifest::command("absent"));
            let removed = absent
                .install(&installer, &fixture.catalog, false, &Uninterrupted)
                .unwrap();
            receipt_action(&installer, ReceiptAction::Uninstall, &removed.receipts).unwrap();
            selected.extend(removed.receipts);
        }
        if holds(LifecycleCode::TrustDenied) {
            fixture.trust.revoke(&tool.directory);
        }
        if holds(LifecycleCode::IncompatibleCandidate) {
            fixture.admission.incompatible();
        }

        let before = installer.scope_plan().unwrap().generation();
        let outcome = receipt_action(&installer, ReceiptAction::Rollback, &selected);
        let after = installer.scope_plan().unwrap().generation();
        match conditions.into_iter().find(|code| holds(*code)) {
            Some(first) => {
                assert_eq!(outcome.unwrap_err().code(), first, "{combination:05b}");
                assert_eq!(after, before, "{combination:05b}");
            }
            None => assert_eq!(outcome.unwrap().phase, CommitPhase::Active),
        }
    }
}

#[cfg(feature = "catalog-writer-draft")]
#[derive(Clone, Debug)]
enum Change {
    /// Installs one version of the tool and its dependency.
    Install {
        version: usize,
        activate: bool,
    },
    /// Selects retained or removed receipts by their order of installation.
    Rollback {
        receipt: usize,
        closure: bool,
    },
    Uninstall {
        receipt: usize,
        closure: bool,
    },
    Revoke {
        module: usize,
    },
    /// Trusts a module again under a new authorization.
    Trust {
        module: usize,
    },
}

#[cfg(feature = "catalog-writer-draft")]
const TRUSTED: [&str; 2] = ["tool", "child"];
#[cfg(feature = "catalog-writer-draft")]
const VERSIONS: [&str; 2] = ["1.0.0", "2.0.0"];

#[cfg(feature = "catalog-writer-draft")]
fn change() -> impl Strategy<Value = Change> {
    let selection = (0..6_usize, prop::bool::weighted(0.7));
    prop_oneof![
        4 => (0..VERSIONS.len(), prop::bool::weighted(0.7))
            .prop_map(|(version, activate)| Change::Install { version, activate }),
        3 => selection.clone()
            .prop_map(|(receipt, closure)| Change::Rollback { receipt, closure }),
        2 => selection.prop_map(|(receipt, closure)| Change::Uninstall { receipt, closure }),
        1 => (0..TRUSTED.len()).prop_map(|module| Change::Revoke { module }),
        2 => (0..TRUSTED.len()).prop_map(|module| Change::Trust { module }),
    ]
}

/// The committed generation, read without the code under test.
#[cfg(feature = "catalog-writer-draft")]
#[derive(Clone, Debug, PartialEq)]
struct Committed(Value);

#[cfg(feature = "catalog-writer-draft")]
impl Committed {
    fn read(fixture: &Fixture) -> Self {
        let scope = fixture.scope_directory();
        let read = |path| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap();
        let pointer = read(scope.join("current.json"));
        let name = format!("{}.json", pointer.get("id").unwrap());
        Self(read(scope.join("generations").join(name)))
    }

    fn id(&self) -> u64 {
        self.0.get("id").unwrap().as_u64().unwrap()
    }

    fn rows(&self, name: &str) -> &[Value] {
        self.0.get(name).unwrap().as_array().unwrap()
    }

    fn receipt(&self, id: &Value) -> Option<&Value> {
        self.rows("receipts")
            .iter()
            .find(|row| row.get("id") == Some(id))
    }

    fn dependencies(&self, id: &Value) -> Vec<Value> {
        let Some(receipt) = self.receipt(id) else {
            return Vec::new();
        };
        let edges = receipt.get("dependencies").unwrap().as_array().unwrap();
        edges
            .iter()
            .map(|edge| edge.get(1).unwrap().clone())
            .collect()
    }
}

#[cfg(feature = "catalog-writer-draft")]
struct Sequence {
    fixture: Fixture,
    tools: [[Package; 2]; 2],
    /// Current authorization of each trusted module.
    trust: [Option<u64>; 2],
    serial: u64,
    /// Every receipt in installation order with its artifact.
    receipts: Vec<(Value, Value)>,
    /// Every activation with the receipt that it selected.
    activations: BTreeMap<String, Value>,
    /// Activations that a later generation no longer contains.
    replaced: BTreeSet<String>,
    captured: Vec<ContributionBinding>,
    current: Option<Committed>,
    started: u32,
    refused: BTreeSet<&'static str>,
}

#[cfg(feature = "catalog-writer-draft")]
impl Sequence {
    fn new() -> Self {
        let fixture = Fixture::new();
        let tools = VERSIONS.map(|version| {
            let child = fixture.publish("child", version, Manifest::command("child"));
            let dependency = json!([{"module":"fixture/child","version":format!("={version}")}]);
            let manifest = Manifest::command("tool");
            let tool = fixture.publish_with("tool", version, manifest, &dependency);
            [tool, child]
        });
        Self {
            fixture,
            tools,
            trust: [Some(1); 2],
            serial: 1,
            receipts: Vec::new(),
            activations: BTreeMap::new(),
            replaced: BTreeSet::new(),
            captured: Vec::new(),
            current: None,
            started: 0,
            refused: BTreeSet::new(),
        }
    }

    fn select(&self, receipt: usize, closure: bool) -> Vec<ReceiptId> {
        let Some((id, _)) = self.receipts.get(receipt % self.receipts.len().max(1)) else {
            return Vec::new();
        };
        let mut selected = vec![id.clone()];
        if let Some(current) = self.current.as_ref().filter(|_| closure) {
            selected.extend(current.dependencies(id));
        }
        let decode = |id| serde_json::from_value(id).unwrap();
        selected.into_iter().map(decode).collect()
    }

    fn apply(&mut self, change: &Change) -> Option<Result<Publication, LifecycleError>> {
        let installer = self.fixture.installer();
        match *change {
            Change::Install { version, activate } => {
                let [tool, child] = &self.tools[version];
                let lock = self.fixture.lock_with_edges(&[tool, child], &["child"]);
                Some(add(&installer, lock, activate, &Uninterrupted))
            }
            Change::Rollback { receipt, closure } => {
                let ids = self.select(receipt, closure);
                (!ids.is_empty()).then(|| receipt_action(&installer, ReceiptAction::Rollback, &ids))
            }
            Change::Uninstall { receipt, closure } => {
                let ids = self.select(receipt, closure);
                (!ids.is_empty())
                    .then(|| receipt_action(&installer, ReceiptAction::Uninstall, &ids))
            }
            Change::Revoke { module } => {
                self.trust[module] = None;
                self.fixture.trust.authorize_module(TRUSTED[module], None);
                None
            }
            Change::Trust { module } => {
                self.serial += 1;
                self.trust[module] = Some(self.serial);
                let id = Some(TrustId(self.serial));
                self.fixture.trust.authorize_module(TRUSTED[module], id);
                None
            }
        }
    }

    /// Whether an activation and its exact dependencies hold their current authorizations.
    fn eligible(&self, activation: &Value) -> bool {
        let trust = activation.get("trust").unwrap().as_array().unwrap();
        let current = self.current.as_ref().unwrap();
        trust.iter().all(|entry| {
            let receipt = current.receipt(entry.get(0).unwrap()).unwrap();
            let module = receipt.pointer("/artifact/module").unwrap();
            let position = TRUSTED
                .iter()
                .position(|name| *module == json!(format!("fixture/{name}")))
                .unwrap();
            entry.get(1).unwrap().as_u64() == self.trust[position]
        })
    }

    fn step(&mut self, change: &Change) -> Result<(), TestCaseError> {
        let outcome = self.apply(change);
        if self.current.is_none() && !matches!(outcome, Some(Ok(_))) {
            return Ok(());
        }
        let next = Committed::read(&self.fixture);
        let previous = self.current.as_ref();
        match &outcome {
            Some(Ok(publication)) if publication.phase != CommitPhase::Unchanged => {
                prop_assert!(previous.is_none_or(|previous| previous.id() < next.id()));
                prop_assert_eq!(json!(publication.generation), json!(next.id()));
            }
            // A refused or repeated operation and a trust change publish nothing.
            _ => prop_assert_eq!(previous, Some(&next)),
        }
        if let Some(Err(error)) = &outcome {
            self.refused.insert(error.code().as_str());
        }

        for receipt in next.rows("receipts") {
            let (id, artifact) = (receipt.get("id").unwrap(), receipt.get("artifact").unwrap());
            match self.receipts.iter().find(|(known, _)| known == id) {
                Some((_, known)) => {
                    prop_assert_eq!(known, artifact);
                    prop_assert!(previous.is_some_and(|previous| previous.receipt(id).is_some()));
                }
                None => self.receipts.push((id.clone(), artifact.clone())),
            }
            for dependency in next.dependencies(id) {
                prop_assert!(next.receipt(&dependency).is_some());
            }
        }
        let active: BTreeMap<_, _> = next
            .rows("active")
            .iter()
            .map(|row| (row.get("id").unwrap().to_string(), row))
            .collect();
        for (id, activation) in &active {
            let receipt = activation.get("receipt").unwrap();
            prop_assert!(!self.replaced.contains(id), "{} returned", id);
            let known = self
                .activations
                .entry(id.clone())
                .or_insert(receipt.clone());
            prop_assert_eq!(&*known, receipt);
            for dependency in next.dependencies(receipt) {
                let selected = |row: &&Value| row.get("receipt") == Some(&dependency);
                prop_assert!(active.values().any(selected), "{} is inactive", dependency);
            }
        }
        let gone = self
            .activations
            .keys()
            .filter(|id| !active.contains_key(*id));
        self.replaced.extend(gone.cloned().collect::<Vec<_>>());
        self.current = Some(next.clone());
        self.check_starts(&next)
    }

    /// Attempts every binding that any earlier generation offered.
    fn check_starts(&mut self, committed: &Committed) -> Result<(), TestCaseError> {
        let installer = self.fixture.installer();
        let offered = installer.bindings().unwrap();
        for binding in &offered {
            if !self.captured.contains(binding) {
                self.captured.push(binding.clone());
            }
        }
        for binding in &self.captured {
            let activation = committed.rows("active").iter().find(|row| {
                row.get("id") == Some(&json!(binding.activation))
                    && row.get("receipt") == Some(&json!(binding.receipt))
            });
            let expected = match activation {
                None => Err(LifecycleCode::ActivationStale),
                Some(activation) if self.eligible(activation) => Ok(()),
                Some(_) => Err(LifecycleCode::TrustDenied),
            };
            let started = installer
                .authorize(binding)
                .and_then(|lease| lease.start(|_| Ok(())))
                .map(|_| ())
                .map_err(|error| error.code());
            prop_assert_eq!(started, expected, "{:?}", binding);
            prop_assert_eq!(offered.contains(binding), expected.is_ok());
            self.started += u32::from(expected.is_ok());
        }
        Ok(())
    }
}

#[cfg(feature = "catalog-writer-draft")]
#[test]
#[trace(
    "FR-060-AC-1",
    "FR-062-AC-4",
    "FR-062-AC-6",
    "FR-064-AC-1",
    "FR-064-AC-7"
)]
fn operation_sequences_start_only_the_current_trusted_activations() {
    let mut runner = TestRunner::new(ProptestConfig {
        cases: 48,
        rng_seed: RngSeed::Fixed(2359),
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    let started = Cell::new(0);
    let refused = Cell::new(BTreeSet::new());
    runner
        .run(&prop::collection::vec(change(), 4..=12), |changes| {
            let mut sequence = Sequence::new();
            for change in &changes {
                sequence.step(change)?;
            }
            started.set(started.get() + sequence.started);
            let mut codes = refused.take();
            codes.extend(sequence.refused);
            refused.set(codes);
            Ok(())
        })
        .unwrap();
    // The generator must reach use and each refusal of a receipt operation.
    let refused = refused.into_inner();
    assert!(started.get() > 100, "{started:?}");
    for code in ["dependency_in_use", "receipt_missing", "trust_denied"] {
        assert!(refused.contains(code), "{refused:?}");
    }
}
