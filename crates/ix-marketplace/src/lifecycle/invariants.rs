// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Pure lifecycle decisions shared by the host and the Kani harnesses.

// FR-061-AC-4. Only relative, nonempty ASCII segments may enter staging.
pub(super) fn valid_member(name: &[u8]) -> bool {
    if name.len() > 1024 {
        return false;
    }
    let mut depth = 1;
    let mut complete = false;
    for &byte in name {
        match byte {
            b'/' if complete && depth < 64 => {
                depth += 1;
                complete = false;
            }
            b'.' => complete = false,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' => complete = true,
            _ => return false,
        }
    }
    complete
}

// FR-061-AC-4. Neither expansion ceiling may be bypassed by a wrapped sum.
pub(super) fn expanded_size(
    used: u64,
    member: u64,
    member_limit: u64,
    expanded_limit: u64,
) -> Option<u64> {
    if member > member_limit {
        return None;
    }
    used.checked_add(member)
        .filter(|total| *total <= expanded_limit)
}

// FR-063-AC-6, FR-063-AC-7, FR-063-AC-11. The caller retains the locked owner until cleanup ends.
pub(super) fn may_reclaim(
    candidate_owned: bool,
    referenced: bool,
    lock: impl FnOnce() -> bool,
) -> bool {
    candidate_owned && !referenced && lock()
}

// FR-061-AC-3. A decision for identical bytes from a different origin is insufficient.
pub(super) fn trusted<P: Eq + Copy, I: Eq + Copy, O: Eq + Copy, Id>(
    mut decisions: impl Iterator<Item = (P, I, O, Id)>,
    project: P,
    artifact: I,
    origin: O,
) -> Option<Id> {
    decisions.find_map(|(scope, identity, source, id)| {
        (scope == project && identity == artifact && source == origin).then_some(id)
    })
}

// FR-130-AC-3. Bind the route to its command contribution and exact activation.
pub(super) fn grants<R: Eq + ?Sized, B: Eq + Copy>(
    state_root: &R,
    authority_root: &R,
    contribution: Option<&str>,
    command: &[impl AsRef<str>],
    requested: B,
    recorded: B,
) -> bool {
    state_root == authority_root
        && contribution.is_some()
        && contribution == command.first().map(AsRef::as_ref)
        && requested == recorded
}

// FR-062-AC-1. The plan seal covers the complete selection and predecessor.
// Receipt operations additionally bind the action supplied by the caller.
pub(super) fn approved<P: Eq, S: Eq + Copy>(seal: &P, plan: &P, planned: S, requested: S) -> bool {
    seal == plan && planned == requested
}

// FR-063-AC-5. Unchanged activations may survive publication of a later generation.
pub(super) fn valid_activation<S: Eq + Copy>(
    scope: S,
    expected: S,
    generation: u64,
    snapshot: u64,
    trust_ids: impl IntoIterator<Item = u64>,
) -> bool {
    scope == expected
        && (1..=snapshot).contains(&generation)
        && trust_ids.into_iter().all(|id| id != 0)
}

/// Which side of an interrupted publication the durable reference selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ObservedReference {
    Predecessor,
    Successor,
}

// FR-063-AC-3 and FR-063-AC-8. Recovery can confirm only the observed reference.
pub(super) fn observed_reference<G: Ord + Copy, S: Eq>(
    marker: (u8, &S),
    store: (u8, &S),
    predecessor: G,
    successor: G,
    observed: G,
) -> Option<ObservedReference> {
    if marker != store || predecessor >= successor {
        return None;
    }
    if observed == predecessor {
        Some(ObservedReference::Predecessor)
    } else if observed == successor {
        Some(ObservedReference::Successor)
    } else {
        None
    }
}
