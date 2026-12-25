// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bounded model of module publication, recovery and operator authority (IT-006).
//!
//! The search visits every reachable state of two writers, one operation start,
//! one revocation with restored trust, one unrelated authority change,
//! publication repair and authority repair.
//! A step is one lock change, one durable write or one visible rename, so every
//! interleaving of those steps is covered within the bounds. The scope holds one
//! module that depends on another, and version 1 of both is active at first.
//!
//! The step order mirrors `Store::commit`, `Store::repair`,
//! `Installer::authorize` and `AuthorityStore`. `tests/lifecycle/interruption.rs`
//! checks the same boundaries on real storage.

#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use ix_trace_rs::trace;

/// Generations that the bounds can reach: the first one and two commits by each writer.
const GENERATIONS: usize = 6;

/// One protocol step that a weakened model leaves out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Omitted {
    /// Publish without recording an intent.
    Intent,
    /// Retire the intent before the reference is durable.
    ReferenceSync,
    /// Publish without the exclusive publication gate.
    Gate,
    /// Publish without comparing the planned generation.
    PlanCheck,
    /// Activate without checking the exact dependency receipts.
    ClosureCheck,
    /// Release the authority lease before the operation starts.
    LeaseUntilStart,
    /// Create a missing authority lock without waiting for scopes.
    Quiescence,
    /// Accept a lease whose lock file was replaced.
    LeaseConfirmation,
    /// Restart the authority serial when the record was lost.
    SerialFloor,
    /// Change the authority record without the root publication guard.
    ChangeGuard,
    /// Change the authority record under a lock file that was replaced.
    ChangeConfirmation,
}

/// The guarantee that a counterexample breaks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Violation {
    /// An operation started while an intent was visible.
    PendingUse,
    /// An operation started from a generation that a power loss can undo.
    UndurableUse,
    /// An operation started from a replaced activation.
    StaleUse,
    /// An operation started without its exact active dependency.
    IncompleteClosure,
    /// An operation started under withdrawn trust.
    RevokedUse,
    /// A writer replaced a generation that it did not plan from.
    LostUpdate,
    /// A power loss undid a reported publication.
    LostCommit,
    /// The reference names neither generation of the intent, or no generation.
    Unrecoverable,
}

/// A trust authorization. Code compares `id`, and `issue` tells reissued IDs apart.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Trust {
    id: u8,
    issue: u8,
}

/// The authority record. Only its trust in the modelled module matters here.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Record {
    trust: Option<Trust>,
    serial: u8,
}

/// The authority record, if any, and the trust issue that it leaves in force.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Authority {
    record: Option<Record>,
    issue: u8,
}

/// An active receipt of one module.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Active {
    /// The receipt, which pins the dependency receipt of the same version.
    version: u8,
    /// The generation that created the activation.
    activation: u8,
    trust: Trust,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Generation {
    dependant: Active,
    dependency: Active,
}

/// Directory entries that a power loss can revert until the directory is synced.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Directory {
    reference: u8,
    intent: Option<(u8, u8)>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Step {
    Idle,
    Lease,
    Root,
    Check,
    Gate,
    Intend,
    SyncIntent,
    Replace,
    SyncReference,
    Retire,
    SyncRetirement,
    Start,
    Ended,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Process {
    step: Step,
    /// Lock file and trust read by an authority lease, or the lock file of a change.
    lease: Option<(u8, Option<Trust>)>,
    /// Planned generation of a writer or captured activation of a start.
    base: u8,
    /// Proposed generation of a writer.
    next: u8,
    /// Whether this is the first of two commits, which installs receipts only.
    installing: bool,
    /// Proposed record of an authority change.
    staged: Option<Record>,
}

impl Process {
    const IDLE: Self = Self {
        step: Step::Idle,
        lease: None,
        base: 0,
        next: 0,
        installing: false,
        staged: None,
    };

    fn end(&mut self) {
        *self = Self {
            step: Step::Ended,
            ..Self::IDLE
        };
    }
}

const UPGRADE: usize = 0;
const ROLLBACK: usize = 1;
const START: usize = 2;
const REPAIR: usize = 3;
const RESTORE: usize = 4;
/// Revokes trust, then records it again.
const CHANGE: usize = 5;
/// Records a decision about something else, such as a grant.
const UNRELATED: usize = 6;
const PROCESSES: usize = 7;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct State {
    visible: Directory,
    durable: Directory,
    generations: [Option<Generation>; GENERATIONS],
    /// Highest allocated generation.
    serial: u8,
    /// Last generation that a writer reported as committed.
    reported: u8,
    /// Whether the rollback selected only the dependant.
    partial: bool,
    root: Option<usize>,
    gate: Option<usize>,
    gate_shared: bool,
    /// Current authority lock file, or `None` after its loss.
    lock_file: Option<u8>,
    lock_files: u8,
    authority: Authority,
    durable_authority: Authority,
    /// Remaining changes of the modelled trust: a revocation, then restored trust.
    changes: u8,
    /// Remaining authority changes about something else.
    unrelated: u8,
    /// Remaining process stops and power losses.
    stops: u8,
    /// Remaining losses of an authority file.
    losses: u8,
    processes: [Process; PROCESSES],
    /// Whether any operation has started, and from which version.
    started: [bool; 2],
}

/// Which processes and faults a search includes.
#[derive(Clone, Copy, Debug)]
struct Bounds {
    upgrade: bool,
    rollback: bool,
    changes: u8,
    unrelated: u8,
    stops: u8,
    losses: u8,
}

impl State {
    fn new(bounds: Bounds) -> Self {
        let trust = Trust { id: 1, issue: 1 };
        let active = Active {
            version: 1,
            activation: 0,
            trust,
        };
        let mut generations = [None; GENERATIONS];
        generations[0] = Some(Generation {
            dependant: active,
            dependency: active,
        });
        let directory = Directory {
            reference: 0,
            intent: None,
        };
        let mut processes = [Process::IDLE; PROCESSES];
        if bounds.upgrade {
            processes[UPGRADE].installing = true;
        } else {
            processes[UPGRADE].end();
        }
        if !bounds.rollback {
            processes[ROLLBACK].end();
        }
        let authority = Authority {
            record: Some(Record {
                trust: Some(trust),
                serial: 1,
            }),
            issue: 1,
        };
        Self {
            visible: directory,
            durable: directory,
            generations,
            serial: 0,
            reported: 0,
            partial: false,
            root: None,
            gate: None,
            gate_shared: false,
            lock_file: Some(1),
            lock_files: 1,
            authority,
            durable_authority: authority,
            changes: bounds.changes,
            unrelated: bounds.unrelated,
            stops: bounds.stops,
            losses: bounds.losses,
            processes,
            started: [false; 2],
        }
    }

    fn current(&self) -> Generation {
        self.generations[usize::from(self.visible.reference)].unwrap()
    }

    /// Whether a reader can select the committed generation now.
    fn readable(&self) -> bool {
        self.gate.is_none() && self.visible.intent.is_none()
    }

    /// Whether an authority change holds this lock file exclusively.
    fn changing(&self, file: u8) -> bool {
        [CHANGE, UNRELATED].iter().any(|process| {
            let lease = self.processes[*process].lease;
            lease.is_some_and(|(held, _)| held == file)
        })
    }

    fn trust(&self) -> Option<Trust> {
        self.authority.record?.trust
    }

    fn sync(&mut self) {
        self.durable = self.visible;
    }

    fn release(&mut self, process: usize) {
        if self.root == Some(process) {
            self.root = None;
        }
        if self.gate == Some(process) {
            self.gate = None;
        }
        if process == START {
            self.gate_shared = false;
        }
    }

    fn end(&mut self, process: usize) {
        self.release(process);
        self.processes[process].end();
    }
}

type Successor = (String, Result<State, Violation>);

struct Model {
    omitted: Option<Omitted>,
}

impl Model {
    fn omits(&self, step: Omitted) -> bool {
        self.omitted == Some(step)
    }

    fn successors(&self, state: &State) -> Vec<Successor> {
        let mut steps = Vec::new();
        for writer in [UPGRADE, ROLLBACK] {
            self.write(state, writer, &mut steps);
        }
        self.start(state, &mut steps);
        self.repair(state, &mut steps);
        self.restore(state, &mut steps);
        for process in [CHANGE, UNRELATED] {
            self.change(state, process, &mut steps);
        }
        Self::fail(state, &mut steps);
        steps
    }

    /// One step of `Installer::install` or `Installer::rollback`.
    fn write(&self, state: &State, writer: usize, steps: &mut Vec<Successor>) {
        let mut next = *state;
        let process = &mut next.processes[writer];
        let name = if writer == UPGRADE {
            "upgrade"
        } else {
            "rollback"
        };
        let step = process.step;
        match step {
            Step::Idle if state.readable() => {
                process.base = state.visible.reference;
                process.step = Step::Lease;
                if writer == ROLLBACK {
                    let mut partial = next;
                    partial.partial = true;
                    steps.push((format!("{name}: Plan dependant only"), Ok(partial)));
                }
            }
            // An absent record gives a lease that authorizes nothing.
            Step::Lease => match (state.lock_file, state.authority.record) {
                (_, None) | (None, _) => next.end(writer),
                (Some(file), Some(_)) if state.changing(file) => return,
                (Some(file), Some(record)) => {
                    process.lease = Some((file, record.trust));
                    process.step = Step::Root;
                }
            },
            Step::Root if state.root.is_none() => {
                next.root = Some(writer);
                process.step = Step::Check;
            }
            Step::Check if state.gate.is_none() => match self.propose(state, writer) {
                Some(proposed) => {
                    next.serial += 1;
                    next.generations[usize::from(next.serial)] = Some(proposed);
                    let process = &mut next.processes[writer];
                    process.next = next.serial;
                    process.step = Step::Gate;
                }
                None => next.end(writer),
            },
            Step::Gate
                if state.gate.is_none() && (!state.gate_shared || self.omits(Omitted::Gate)) =>
            {
                if !self.omits(Omitted::Gate) {
                    next.gate = Some(writer);
                }
                process.step = if self.omits(Omitted::Intent) {
                    Step::Replace
                } else {
                    Step::Intend
                };
            }
            Step::Intend => {
                next.visible.intent = Some((state.visible.reference, process.next));
                process.step = Step::SyncIntent;
            }
            Step::SyncIntent => {
                process.step = Step::Replace;
                next.sync();
            }
            Step::Replace => {
                if state.visible.reference != process.base {
                    steps.push((format!("{name}: {step:?}"), Err(Violation::LostUpdate)));
                    return;
                }
                next.visible.reference = process.next;
                process.step = if self.omits(Omitted::ReferenceSync) {
                    Step::Retire
                } else {
                    Step::SyncReference
                };
            }
            Step::SyncReference => {
                process.step = Step::Retire;
                next.sync();
            }
            Step::Retire => {
                next.visible.intent = None;
                process.step = Step::SyncRetirement;
            }
            Step::SyncRetirement => {
                next.reported = process.next;
                next.durable = next.visible;
                if process.installing {
                    // The activation continues under the same root guard.
                    process.installing = false;
                    process.base = process.next;
                    process.step = Step::Check;
                    next.gate = None;
                } else {
                    next.end(writer);
                }
            }
            _ => return,
        }
        steps.push((format!("{name}: {step:?}"), Ok(next)));
    }

    /// The guards of a publication and the generation that they admit.
    fn propose(&self, state: &State, writer: usize) -> Option<Generation> {
        let process = state.processes[writer];
        let trust = self.authorize(state, process)?;
        let planned = process.base == state.visible.reference || self.omits(Omitted::PlanCheck);
        if state.visible.intent.is_some() || !planned {
            return None;
        }
        let mut proposed = state.current();
        if process.installing {
            return Some(proposed);
        }
        let selected = Active {
            version: if writer == UPGRADE { 2 } else { 1 },
            activation: state.serial + 1,
            trust,
        };
        proposed.dependant = selected;
        if writer == UPGRADE || !state.partial {
            proposed.dependency = selected;
        }
        let complete = proposed.dependency.version == proposed.dependant.version
            && proposed.dependency.trust.id == trust.id;
        (complete || self.omits(Omitted::ClosureCheck)).then_some(proposed)
    }

    /// The current trust that a lease conveys at final authorization.
    fn authorize(&self, state: &State, process: Process) -> Option<Trust> {
        let (file, trust) = process.lease?;
        let current = state.lock_file == Some(file) || self.omits(Omitted::LeaseConfirmation);
        trust.filter(|_| current)
    }

    /// One step of `Installer::select`, `Installer::authorize` and `ReceiptLease::start`.
    fn start(&self, state: &State, steps: &mut Vec<Successor>) {
        let mut next = *state;
        let process = &mut next.processes[START];
        let step = process.step;
        match step {
            Step::Idle => {
                // The captured activation may be older than the committed one.
                process.step = Step::Lease;
                steps.push(("start: Use captured binding".to_owned(), Ok(next)));
                let activation = state.current().dependant.activation;
                if !state.readable() || activation == state.processes[START].base {
                    return;
                }
                next.processes[START].base = activation;
            }
            Step::Lease => match (state.lock_file, state.authority.record) {
                (Some(file), Some(_)) if state.changing(file) => return,
                (Some(file), Some(record)) => {
                    process.lease = Some((file, record.trust));
                    process.step = Step::Gate;
                }
                _ => process.step = Step::Idle,
            },
            Step::Gate if state.gate.is_none() => {
                next.gate_shared = true;
                process.step = Step::Check;
            }
            Step::Check => {
                let selected = state.current();
                let trust = self.authorize(state, *process).map(|trust| trust.id);
                let eligible = state.visible.intent.is_none()
                    && selected.dependant.activation == process.base
                    && [selected.dependant, selected.dependency]
                        .iter()
                        .all(|active| Some(active.trust.id) == trust);
                if eligible {
                    process.step = Step::Start;
                    if self.omits(Omitted::LeaseUntilStart) {
                        process.lease = None;
                    }
                } else {
                    process.step = Step::Idle;
                    process.lease = None;
                    next.release(START);
                }
            }
            Step::Start => {
                if let Some(violation) = Self::misuse(state) {
                    steps.push(("start: Start".to_owned(), Err(violation)));
                    return;
                }
                let version = state.current().dependant.version;
                next.started[usize::from(version - 1)] = true;
                process.step = Step::Idle;
                process.lease = None;
                next.release(START);
            }
            _ => return,
        }
        steps.push((format!("start: {step:?}"), Ok(next)));
    }

    /// The guarantee that an operation start in this state breaks.
    fn misuse(state: &State) -> Option<Violation> {
        let selected = state.current();
        // A change is in force from its report, which follows the durable write.
        let reported = state.processes[CHANGE].step != Step::SyncReference;
        let withdrawn = |active: Active| reported && active.trust.issue != state.authority.issue;
        if state.visible.intent.is_some() {
            Some(Violation::PendingUse)
        } else if state.durable.reference != state.visible.reference {
            Some(Violation::UndurableUse)
        } else if selected.dependant.activation != state.processes[START].base {
            Some(Violation::StaleUse)
        } else if selected.dependency.version != selected.dependant.version {
            Some(Violation::IncompleteClosure)
        } else if withdrawn(selected.dependant) || withdrawn(selected.dependency) {
            Some(Violation::RevokedUse)
        } else {
            None
        }
    }

    /// One step of `Store::repair`, which an operator can always repeat.
    fn repair(&self, state: &State, steps: &mut Vec<Successor>) {
        let mut next = *state;
        let process = &mut next.processes[REPAIR];
        let step = process.step;
        match step {
            Step::Idle if state.visible.intent.is_some() => process.step = Step::Root,
            Step::Root if state.root.is_none() => {
                next.root = Some(REPAIR);
                process.step = Step::Gate;
            }
            Step::Gate if state.gate.is_none() && !state.gate_shared => {
                next.gate = Some(REPAIR);
                process.step = match state.visible.intent {
                    None => Step::SyncRetirement,
                    Some(_) if self.omits(Omitted::ReferenceSync) => Step::Retire,
                    Some(_) => Step::SyncReference,
                };
            }
            Step::SyncReference => {
                process.step = Step::Retire;
                next.sync();
            }
            Step::Retire => {
                next.visible.intent = None;
                process.step = Step::SyncRetirement;
            }
            Step::SyncRetirement => {
                process.step = Step::Idle;
                next.sync();
                next.release(REPAIR);
            }
            _ => return,
        }
        steps.push((format!("repair: {step:?}"), Ok(next)));
    }

    /// One step of `AuthorityStore::repair`.
    fn restore(&self, state: &State, steps: &mut Vec<Successor>) {
        let mut next = *state;
        let process = &mut next.processes[RESTORE];
        let step = process.step;
        match step {
            Step::Idle if state.authority.record.is_some() && state.lock_file.is_none() => {
                process.step = if self.omits(Omitted::Quiescence) {
                    Step::Replace
                } else {
                    Step::Root
                };
            }
            Step::Root if state.root.is_none() => {
                next.root = Some(RESTORE);
                process.step = Step::Gate;
            }
            Step::Gate if state.gate.is_none() && !state.gate_shared => {
                next.gate = Some(RESTORE);
                process.step = Step::Replace;
            }
            Step::Replace => {
                if state.lock_file.is_none() {
                    next.lock_files += 1;
                    next.lock_file = Some(next.lock_files);
                }
                process.step = Step::Idle;
                next.release(RESTORE);
            }
            _ => return,
        }
        steps.push((format!("restore lock: {step:?}"), Ok(next)));
    }

    /// One step of `AuthorityStore::change`.
    fn change(&self, state: &State, process: usize, steps: &mut Vec<Successor>) {
        let mut next = *state;
        let changer = &mut next.processes[process];
        let step = changer.step;
        let remaining = if process == CHANGE {
            state.changes
        } else {
            state.unrelated
        };
        match step {
            Step::Idle if remaining > 0 => match state.lock_file {
                Some(file) => {
                    let leased = |item: &Process| item.lease.is_some_and(|(held, _)| held == file);
                    if state.processes.iter().any(leased) {
                        return;
                    }
                    changer.lease = Some((file, None));
                    changer.step = if self.omits(Omitted::ChangeGuard) {
                        Step::Check
                    } else {
                        Step::Root
                    };
                }
                // Only the first change of an absent record creates the lock.
                None if state.authority.record.is_none()
                    && state.root.is_none()
                    && state.gate.is_none()
                    && !state.gate_shared =>
                {
                    next.lock_files += 1;
                    next.lock_file = Some(next.lock_files);
                }
                None => return,
            },
            Step::Root if state.root.is_none() => {
                changer.step = Step::Check;
                next.root = Some(process);
            }
            Step::Check => {
                let held = changer.lease.map(|(file, _)| file);
                if state.lock_file == held || self.omits(Omitted::ChangeConfirmation) {
                    changer.staged = Some(self.edit(state, process));
                    changer.step = Step::Replace;
                    if process == CHANGE {
                        next.changes -= 1;
                    } else {
                        next.unrelated -= 1;
                    }
                } else {
                    *changer = Process::IDLE;
                    next.release(process);
                }
            }
            Step::Replace => {
                next.authority.record = changer.staged;
                changer.step = Step::SyncReference;
                next.authority.issue += u8::from(process == CHANGE);
            }
            Step::SyncReference => {
                *changer = Process::IDLE;
                next.durable_authority = next.authority;
                next.release(process);
            }
            _ => return,
        }
        // The record is already replaced in the last step.
        let revokes = match state.processes[process].staged {
            Some(staged) => staged.trust.is_none(),
            None => state.trust().is_some(),
        };
        let name = match (process, revokes) {
            (UNRELATED, _) => "unrelated change",
            (_, true) => "revoke",
            (_, false) => "trust again",
        };
        steps.push((format!("{name}: {step:?}"), Ok(next)));
    }

    /// The record that a change proposes from the one that it reads under its lock.
    fn edit(&self, state: &State, process: usize) -> Record {
        let mut record = state.authority.record.unwrap_or_else(|| {
            let retained = state.generations.iter().flatten();
            let referenced =
                retained.flat_map(|item| [item.dependant.trust.id, item.dependency.trust.id]);
            let floor = referenced
                .max()
                .filter(|_| !self.omits(Omitted::SerialFloor));
            Record {
                trust: None,
                serial: floor.unwrap_or(0),
            }
        });
        if process == CHANGE && record.trust.is_some() {
            record.trust = None;
            return record;
        }
        record.serial += 1;
        if process == CHANGE {
            record.trust = Some(Trust {
                id: record.serial,
                issue: state.authority.issue + 1,
            });
        }
        record
    }

    fn fail(state: &State, steps: &mut Vec<Successor>) {
        if state.losses > 0 {
            if state.lock_file.is_some() {
                let mut next = *state;
                next.losses -= 1;
                next.lock_file = None;
                steps.push(("lose authority lock".to_owned(), Ok(next)));
            }
            if state.authority.record.is_some() {
                let mut next = *state;
                next.losses -= 1;
                next.authority.record = None;
                next.durable_authority = next.authority;
                steps.push(("lose authority record".to_owned(), Ok(next)));
            }
        }
        if state.stops == 0 {
            return;
        }
        for process in [UPGRADE, ROLLBACK, REPAIR, CHANGE, UNRELATED] {
            if matches!(state.processes[process].step, Step::Idle | Step::Ended) {
                continue;
            }
            let mut next = *state;
            next.stops -= 1;
            next.end(process);
            if process >= REPAIR {
                next.processes[process] = Process::IDLE;
            }
            steps.push((format!("stop process {process}"), Ok(next)));
        }
        for reference in [state.visible.reference, state.durable.reference] {
            for (intent, authority) in [
                (state.visible.intent, state.authority),
                (state.visible.intent, state.durable_authority),
                (state.durable.intent, state.authority),
                (state.durable.intent, state.durable_authority),
            ] {
                let mut next = *state;
                next.stops -= 1;
                for process in 0..PROCESSES {
                    next.release(process);
                }
                next.processes[UPGRADE].end();
                next.processes[ROLLBACK].end();
                for process in [REPAIR, RESTORE, CHANGE, UNRELATED] {
                    next.processes[process] = Process::IDLE;
                }
                next.processes[START] = Process {
                    base: state.processes[START].base,
                    ..Process::IDLE
                };
                next.visible = Directory { reference, intent };
                next.sync();
                next.authority = authority;
                next.durable_authority = authority;
                let result = if reference < state.reported {
                    Err(Violation::LostCommit)
                } else {
                    Ok(next)
                };
                steps.push((
                    format!("lose power, keep reference {reference}, intent {intent:?} and {authority:?}"),
                    result,
                ));
            }
        }
    }

    /// Conditions of every state, whether or not an operation starts in it.
    fn check(state: &State) -> Option<Violation> {
        let reference = state.visible.reference;
        let named = state.generations[usize::from(reference)].is_some();
        let covered = state
            .visible
            .intent
            .is_none_or(|(predecessor, successor)| [predecessor, successor].contains(&reference));
        (!named || !covered).then_some(Violation::Unrecoverable)
    }

    /// Searches breadth first, so a returned counterexample has the fewest steps.
    fn search(&self, bounds: Bounds) -> Search {
        let first = State::new(bounds);
        let mut seen = HashMap::from([(first, 0_usize)]);
        let mut visited = vec![(first, 0_usize, String::from("begin"))];
        let mut position = 0;
        while let Some((state, ..)) = visited.get(position) {
            for (label, result) in self.successors(&state.clone()) {
                let result = result.and_then(|next| match Self::check(&next) {
                    Some(violation) => Err(violation),
                    None => Ok(next),
                });
                match result {
                    Ok(next) => {
                        if let Entry::Vacant(entry) = seen.entry(next) {
                            entry.insert(visited.len());
                            visited.push((next, position, label));
                        }
                    }
                    Err(violation) => {
                        let mut trace = vec![label];
                        let mut step = position;
                        while step != 0 {
                            let (_, parent, label) = &visited[step];
                            trace.push(label.clone());
                            step = *parent;
                        }
                        trace.reverse();
                        return Search::Counterexample(violation, trace);
                    }
                }
            }
            position += 1;
        }
        Search::Exhausted(visited.into_iter().map(|(state, ..)| state).collect())
    }
}

enum Search {
    /// Every reachable state, none of which breaks a guarantee.
    Exhausted(Vec<State>),
    Counterexample(Violation, Vec<String>),
}

const PUBLICATION: Bounds = Bounds {
    upgrade: true,
    rollback: true,
    changes: 2,
    unrelated: 0,
    stops: 2,
    losses: 0,
};

const AUTHORITY: Bounds = Bounds {
    upgrade: false,
    rollback: true,
    changes: 2,
    unrelated: 1,
    stops: 1,
    losses: 2,
};

fn exhausted(bounds: Bounds) -> Vec<State> {
    match (Model { omitted: None }).search(bounds) {
        Search::Exhausted(states) => {
            println!("{bounds:?}: {} states", states.len());
            states
        }
        Search::Counterexample(violation, trace) => panic!("{violation:?}: {trace:#?}"),
    }
}

/// Whether some state satisfies a condition that the guarantees must not make unreachable.
fn reaches(states: &[State], condition: impl Fn(&State) -> bool) {
    assert!(states.iter().any(condition), "the bounds do not reach it");
}

#[test]
#[trace(
    "FR-062-AC-2",
    "FR-062-AC-3",
    "FR-062-AC-9",
    "FR-063-AC-1",
    "FR-063-AC-2",
    "FR-063-AC-3",
    "FR-063-AC-9",
    "FR-064-AC-1",
    "FR-064-AC-3"
)]
fn every_publication_interleaving_starts_only_committed_and_trusted_modules() {
    let states = exhausted(PUBLICATION);
    reaches(&states, |state| state.started == [true, true]);
    // Both writers commit: the upgrade twice and a later rollback once.
    reaches(&states, |state| {
        state.reported == 3 && state.current().dependant.version == 1
    });
    // Each surviving reference of an interrupted publication becomes usable again.
    for committed in [false, true] {
        reaches(&states, |state| {
            state.stops < 2
                && state
                    .visible
                    .intent
                    .is_some_and(|(predecessor, successor)| {
                        state.visible.reference == if committed { successor } else { predecessor }
                    })
        });
    }
    // Every state with a stopped publication can finish its repair.
    for state in states.iter().filter(|state| state.visible.intent.is_some()) {
        let mut state = *state;
        let reference = state.visible.reference;
        for process in 0..PROCESSES {
            state.end(process);
        }
        state.processes[REPAIR] = Process::IDLE;
        while state.visible.intent.is_some() || state.root.is_some() {
            let mut steps = Vec::new();
            (Model { omitted: None }).repair(&state, &mut steps);
            state = steps.pop().unwrap().1.unwrap();
        }
        assert_eq!(state.visible, state.durable);
        assert_eq!(state.visible.reference, reference);
    }
}

#[test]
#[trace(
    "FR-064-AC-3",
    "FR-064-AC-4",
    "FR-130-AC-7",
    "FR-130-AC-8",
    "FR-130-AC-9"
)]
fn every_authority_loss_interleaving_keeps_revocations_in_force() {
    let states = exhausted(AUTHORITY);
    // A start, a revocation and restored trust each follow a restored lock.
    reaches(&states, |state| {
        state.lock_files == 2 && state.authority.record.is_some() && state.trust().is_none()
    });
    reaches(&states, |state| {
        state.lock_files == 2
            && state.trust().is_some_and(|trust| trust.id == 2)
            && state.current().dependant.trust.id == 2
            && state.processes[START].step == Step::Start
    });
    // Trust after a lost record is above the retained activation's authorization.
    reaches(&states, |state| {
        state.losses < 2 && state.trust().is_some_and(|trust| trust.id == 2)
    });
    // The lock is lost while each change is between its check and its write.
    for process in [CHANGE, UNRELATED] {
        reaches(&states, |state| {
            state.lock_file.is_none() && state.processes[process].step == Step::Replace
        });
    }
}

#[test]
#[trace(
    "FR-062-AC-3",
    "FR-062-AC-9",
    "FR-063-AC-3",
    "FR-064-AC-3",
    "FR-130-AC-8"
)]
fn each_omitted_protocol_step_has_a_counterexample() {
    for (omitted, bounds, expected) in [
        (Omitted::Intent, PUBLICATION, Violation::UndurableUse),
        (Omitted::ReferenceSync, PUBLICATION, Violation::UndurableUse),
        (Omitted::Gate, PUBLICATION, Violation::PendingUse),
        (Omitted::PlanCheck, PUBLICATION, Violation::LostUpdate),
        (
            Omitted::ClosureCheck,
            PUBLICATION,
            Violation::IncompleteClosure,
        ),
        (Omitted::LeaseUntilStart, PUBLICATION, Violation::RevokedUse),
        (Omitted::Quiescence, AUTHORITY, Violation::RevokedUse),
        (Omitted::LeaseConfirmation, AUTHORITY, Violation::RevokedUse),
        (Omitted::SerialFloor, AUTHORITY, Violation::RevokedUse),
        (Omitted::ChangeGuard, AUTHORITY, Violation::RevokedUse),
        (
            Omitted::ChangeConfirmation,
            AUTHORITY,
            Violation::RevokedUse,
        ),
    ] {
        let model = Model {
            omitted: Some(omitted),
        };
        match model.search(bounds) {
            Search::Counterexample(violation, trace) => {
                println!(
                    "{omitted:?}: {violation:?} in {} steps: {trace:#?}",
                    trace.len()
                );
                assert_eq!(violation, expected, "{omitted:?}: {trace:#?}");
            }
            Search::Exhausted(states) => {
                panic!(
                    "{omitted:?} has no counterexample in {} states",
                    states.len()
                )
            }
        }
    }
}
