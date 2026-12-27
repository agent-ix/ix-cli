// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Process stops and power losses at every lifecycle boundary (IT-006).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use ix_marketplace::lifecycle::{
    CommitPhase, ContributionBinding, FailurePoint, LifecycleCode, LifecycleControl,
    LifecycleError, ReceiptAction, ReceiptId, Uninterrupted,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::fixture::{CHILD_ROOT, Catalog, Fault, Fixture, FixtureAdmission, Manifest, Trust};
use super::recovery_link::LinkRelease;

const CHILD_STOP: &str = "IX_INSTALLER_TEST_STOP";
/// Exit status of the first [`POINTS`] boundary. The test harness uses lower ones.
const STOPPED: i32 = 150;
const POINTS: [FailurePoint; 11] = [
    FailurePoint::Staged,
    FailurePoint::DirectorySync,
    FailurePoint::GenesisReferenceSync,
    FailurePoint::EnrollmentSync,
    FailurePoint::ContentSync,
    FailurePoint::Prepared,
    FailurePoint::ReferenceSync,
    FailurePoint::RetireRemove,
    FailurePoint::RetireSync,
    FailurePoint::Installed,
    FailurePoint::Activated,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Operation {
    FirstInstall,
    Upgrade,
    Rollback,
    Uninstall,
    Repair,
}

const OPERATIONS: [Operation; 5] = [
    Operation::FirstInstall,
    Operation::Upgrade,
    Operation::Rollback,
    Operation::Uninstall,
    Operation::Repair,
];

/// The state that a stopped process leaves for the next one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Survival {
    /// The operating system keeps every completed write.
    Process,
    /// A power loss also removes the directory change that was not yet synced.
    PowerLoss,
}

/// Exits this process at one boundary, counted from zero.
struct Exit {
    remaining: Cell<usize>,
    root: PathBuf,
}

impl LifecycleControl for Exit {
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        if point == FailurePoint::RetireRemove {
            fs::copy(intent(&self.root), saved_intent(&self.root))?;
        }
        if let Some(remaining) = self.remaining.get().checked_sub(1) {
            self.remaining.set(remaining);
            return Ok(());
        }
        let position = POINTS.iter().position(|item| *item == point).unwrap();
        std::process::exit(STOPPED + i32::try_from(position).unwrap());
    }
}

fn scope_directory(root: &Path) -> PathBuf {
    let scopes = root.join("module-lifecycle/v1/scopes");
    let mut entries = fs::read_dir(scopes).unwrap();
    entries.next().unwrap().unwrap().path()
}

fn intent(root: &Path) -> PathBuf {
    scope_directory(root).join("intent.json")
}

fn saved_intent(root: &Path) -> PathBuf {
    root.with_file_name("saved-intent.json")
}

fn manifest() -> Manifest {
    Manifest::declaring(json!([
        {"key":{"kind":"command","name":"tool"},"members":[]},
        {"key":{"kind":"profile","name":"development"},"members":[]},
    ]))
}

/// A state root on which the operation can run.
fn prepare(operation: Operation) -> Fixture {
    let fixture = Fixture::new();
    let first = LinkRelease::publish(&fixture, "tool", "1.0.0", manifest());
    if operation == Operation::FirstInstall {
        return fixture;
    }
    let installer = fixture.installer();
    first
        .install(&installer, &fixture.catalog, true, &Uninterrupted)
        .unwrap();
    if operation == Operation::Uninstall {
        return fixture;
    }
    let second = LinkRelease::publish(&fixture, "tool", "2.0.0", manifest());
    match operation {
        Operation::Rollback => {
            second
                .install(&installer, &fixture.catalog, true, &Uninterrupted)
                .unwrap();
        }
        Operation::Repair => {
            let error = second
                .install(
                    &installer,
                    &fixture.catalog,
                    true,
                    &Fault(FailurePoint::ReferenceSync),
                )
                .unwrap_err();
            assert_eq!(error.code(), LifecycleCode::PublicationUncertain);
        }
        _ => {}
    }
    fixture
}

fn perform(
    operation: Operation,
    catalog: &Catalog,
    control: &dyn LifecycleControl,
) -> Result<(), LifecycleError> {
    let (trust, admission) = (Trust::default(), FixtureAdmission::default());
    let reservations = BTreeSet::new();
    let installer = catalog.installer(&trust, &admission, &reservations);
    let action = match operation {
        Operation::FirstInstall | Operation::Upgrade => {
            let version = if operation == Operation::FirstInstall {
                "1.0.0"
            } else {
                "2.0.0"
            };
            let release =
                LinkRelease::reopen(catalog.scope.state_root(), "tool", version, manifest());
            return release
                .install(&installer, catalog, true, control)
                .map(|_| ());
        }
        Operation::Repair => return installer.repair(control).map(|_| ()),
        Operation::Rollback => ReceiptAction::Rollback,
        Operation::Uninstall => ReceiptAction::Uninstall,
    };
    let selected: Vec<ReceiptId> = installer
        .list()?
        .iter()
        .filter(|row| row.artifact.version.major == 1)
        .map(|row| row.receipt)
        .collect();
    if selected.is_empty() {
        return Ok(());
    }
    let plan = installer.receipt_plan(action, &selected)?;
    let approval = plan.authorize(|_| true)?;
    match action {
        ReceiptAction::Rollback => installer.rollback(&plan, &approval, control),
        ReceiptAction::Uninstall => installer.uninstall(&plan, &approval, control),
    }
    .map(|_| ())
}

/// Installed modules with their version and whether they are active.
type View = BTreeSet<(String, u64, bool)>;

fn view(fixture: &Fixture) -> Result<View, LifecycleCode> {
    let rows = fixture.installer().list().map_err(|error| error.code())?;
    Ok(rows
        .into_iter()
        .map(|row| {
            assert_eq!(row.ineligible, None);
            let module = row.artifact.module.name().to_owned();
            (module, row.artifact.version.major, row.activation.is_some())
        })
        .collect())
}

/// Every state that an operation commits, from its first to its last.
fn committed(operation: Operation) -> Vec<View> {
    // A repair keeps either side of the upgrade that it recovers.
    let changed = match operation {
        Operation::Repair => Operation::Upgrade,
        _ => operation,
    };
    let fixture = prepare(changed);
    let first = view(&fixture).unwrap();
    perform(changed, &fixture.catalog, &Uninterrupted).unwrap();
    let last = view(&fixture).unwrap();
    // An install commits its receipts before it activates them.
    let known = |module: &str, version| {
        first
            .iter()
            .any(|row| (&*row.0, row.1) == (module, version))
    };
    let received = last
        .iter()
        .filter(|(module, version, _)| !known(module, *version))
        .map(|(module, version, _)| (module.clone(), *version, false));
    let installed = first.iter().cloned().chain(received).collect();
    match operation {
        Operation::Rollback | Operation::Uninstall => vec![first, last],
        _ => vec![first, installed, last],
    }
}

fn starts(fixture: &Fixture, binding: &ContributionBinding) -> Result<(), LifecycleCode> {
    let installer = fixture.installer();
    let lease = installer.authorize(binding).map_err(|error| error.code())?;
    lease.start(|_| Ok(())).map_err(|error| error.code())?;
    Ok(())
}

/// Runs the operation in a new process and returns the boundary that stopped it.
fn stop(operation: Operation, boundary: usize, root: &Path) -> Option<FailurePoint> {
    let position = OPERATIONS.iter().position(|item| *item == operation);
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "interruption::stopped_child", "--test-threads=1"])
        .env(CHILD_ROOT, root)
        .env(CHILD_STOP, format!("{}:{boundary}", position.unwrap()))
        .output()
        .unwrap();
    let status = child.status.code().unwrap();
    if status == 0 {
        let report = String::from_utf8_lossy(&child.stdout);
        assert!(report.contains("1 passed"), "{report}");
        return None;
    }
    let point = usize::try_from(status - STOPPED)
        .ok()
        .and_then(|position| POINTS.get(position).copied());
    assert!(point.is_some(), "{child:?}");
    point
}

#[test]
fn stopped_child() {
    let Ok(stop) = std::env::var(CHILD_STOP) else {
        return;
    };
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).unwrap());
    let (operation, boundary) = stop.split_once(':').unwrap();
    let operation = OPERATIONS.get(operation.parse::<usize>().unwrap()).unwrap();
    let control = Exit {
        remaining: Cell::new(boundary.parse().unwrap()),
        root: root.clone(),
    };
    perform(*operation, &Catalog::beside(&root), &control).unwrap();
}

/// Undoes the one directory change that the boundary had not yet synced.
fn lose_power(root: &Path, point: FailurePoint, contents: &BTreeSet<PathBuf>) {
    let store = root.join("module-lifecycle/v1");
    match point {
        FailurePoint::DirectorySync => {
            // The directories of a state root become durable before its first reference.
            if !scope_directory(root).join("current.json").exists() {
                fs::remove_dir_all(root.join("module-lifecycle")).unwrap();
            }
        }
        FailurePoint::GenesisReferenceSync => {
            fs::remove_file(scope_directory(root).join("current.json")).unwrap();
        }
        FailurePoint::EnrollmentSync => {
            fs::remove_dir_all(store.join("enrolled")).unwrap();
            fs::create_dir(store.join("enrolled")).unwrap();
        }
        FailurePoint::ContentSync => {
            for path in content(root).difference(contents) {
                fs::remove_dir_all(path).unwrap();
            }
        }
        FailurePoint::ReferenceSync => {
            let marker: Value = serde_json::from_slice(&fs::read(intent(root)).unwrap()).unwrap();
            let predecessor = marker.get("predecessor").unwrap();
            let pointer = json!({"version": 1, "id": predecessor}).to_string();
            fs::write(scope_directory(root).join("current.json"), pointer).unwrap();
        }
        FailurePoint::RetireSync => {
            fs::copy(saved_intent(root), intent(root)).unwrap();
        }
        // These boundaries follow a completed sync.
        FailurePoint::Staged
        | FailurePoint::Prepared
        | FailurePoint::RetireRemove
        | FailurePoint::Installed
        | FailurePoint::Activated => {}
    }
}

fn content(root: &Path) -> BTreeSet<PathBuf> {
    match fs::read_dir(root.join("module-lifecycle/v1/content")) {
        Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
        Err(_) => BTreeSet::new(),
    }
}

/// Stops one operation and returns the boundary, or `None` after the last one.
fn interrupt(
    operation: Operation,
    states: &[View],
    boundary: usize,
    survival: Survival,
) -> Option<FailurePoint> {
    let fixture = prepare(operation);
    let root = &fixture.root;
    // A pending publication, which a repair starts from, hides every binding.
    let captured = fixture.installer().bindings().unwrap_or_default();
    let contents = content(root);
    let point = stop(operation, boundary, root)?;
    if survival == Survival::PowerLoss {
        lose_power(root, point, &contents);
    }
    let case = format!("{operation:?} stopped at {point:?} ({boundary}), {survival:?}");

    let pending = matches!(
        point,
        FailurePoint::ReferenceSync | FailurePoint::RetireRemove
    ) || (point == FailurePoint::RetireSync && survival == Survival::PowerLoss);
    if pending {
        recover(&fixture, &captured, &case);
    }
    let recovered = view(&fixture).unwrap();
    assert!(states.contains(&recovered), "{case}: {recovered:?}");
    let active = |view: &View| -> View { view.iter().filter(|row| row.2).cloned().collect() };
    let first = states.first().unwrap();
    for binding in &captured {
        let expected = if active(&recovered) == active(first) {
            Ok(())
        } else {
            Err(LifecycleCode::ActivationStale)
        };
        assert_eq!(starts(&fixture, binding), expected, "{case}");
    }

    perform(operation, &fixture.catalog, &Uninterrupted).unwrap();
    let last = match operation {
        Operation::Repair => &recovered,
        _ => states.last().unwrap(),
    };
    assert_eq!(view(&fixture).as_ref(), Ok(last), "{case}");
    for binding in fixture.installer().bindings().unwrap() {
        assert_eq!(starts(&fixture, &binding), Ok(()), "{case}");
    }
    Some(point)
}

/// Requires that a pending publication refuses use until a repair keeps its reference.
fn recover(fixture: &Fixture, captured: &[ContributionBinding], case: &str) {
    let uncertain = LifecycleCode::PublicationUncertain;
    assert_eq!(view(fixture), Err(uncertain), "{case}");
    for binding in captured {
        assert_eq!(starts(fixture, binding), Err(uncertain), "{case}");
    }
    let refused = perform(Operation::FirstInstall, &fixture.catalog, &Uninterrupted);
    assert_eq!(refused.unwrap_err().code(), uncertain, "{case}");

    let reference = scope_directory(&fixture.root).join("current.json");
    let kept = fs::read(&reference).unwrap();
    let repaired = fixture.installer().repair(&Uninterrupted).unwrap();
    assert_eq!(repaired.phase, CommitPhase::Repaired, "{case}");
    assert_eq!(fs::read(&reference).unwrap(), kept, "{case}");
    let pointer: Value = serde_json::from_slice(&kept).unwrap();
    assert_eq!(
        pointer.get("id"),
        Some(&json!(repaired.generation)),
        "{case}"
    );
}

/// Stops the operation at each boundary under both kinds of survival.
fn every_boundary(operation: Operation, expected: &[FailurePoint]) {
    let states = committed(operation);
    let mut reached = Vec::new();
    while let Some(point) = interrupt(operation, &states, reached.len(), Survival::Process) {
        let lost = interrupt(operation, &states, reached.len(), Survival::PowerLoss);
        assert_eq!(lost, Some(point));
        reached.push(point);
    }
    for point in expected {
        assert!(reached.contains(point), "{point:?} is not in {reached:?}");
    }
}

#[test]
#[trace(
    "FR-063-AC-1",
    "FR-063-AC-2",
    "FR-063-AC-3",
    "FR-063-AC-5",
    "FR-063-AC-10"
)]
fn a_first_install_recovers_from_a_stop_at_every_boundary() {
    every_boundary(Operation::FirstInstall, &POINTS);
}

#[test]
#[trace("FR-062-AC-2", "FR-063-AC-1", "FR-063-AC-2", "FR-063-AC-3")]
fn an_upgrade_recovers_from_a_stop_at_every_boundary() {
    every_boundary(
        Operation::Upgrade,
        &[
            FailurePoint::ContentSync,
            FailurePoint::Prepared,
            FailurePoint::ReferenceSync,
            FailurePoint::RetireSync,
            FailurePoint::Installed,
            FailurePoint::Activated,
        ],
    );
}

const COMMIT: [FailurePoint; 4] = [
    FailurePoint::Prepared,
    FailurePoint::ReferenceSync,
    FailurePoint::RetireRemove,
    FailurePoint::RetireSync,
];

#[test]
#[trace("FR-062-AC-4", "FR-063-AC-3", "FR-063-AC-9")]
fn a_rollback_recovers_from_a_stop_at_every_boundary() {
    every_boundary(Operation::Rollback, &COMMIT);
}

#[test]
#[trace("FR-062-AC-6", "FR-063-AC-3", "FR-063-AC-9")]
fn an_uninstall_recovers_from_a_stop_at_every_boundary() {
    every_boundary(Operation::Uninstall, &COMMIT);
}

#[test]
#[trace("FR-063-AC-3", "FR-063-AC-8", "FR-063-AC-9")]
fn a_repair_recovers_from_a_stop_at_every_boundary() {
    every_boundary(
        Operation::Repair,
        &[
            FailurePoint::ReferenceSync,
            FailurePoint::RetireRemove,
            FailurePoint::RetireSync,
        ],
    );
}
