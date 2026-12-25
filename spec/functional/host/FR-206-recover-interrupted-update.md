---
id: FR-206
title: "Recover an interrupted self-update"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-140"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-141"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-004"
    type: references
---

# Recover an interrupted self-update

## Description

When a self-update starts, the host shall record its phase durably, so that a later start can detect and resolve an interrupted update.

## Behavior

When an update is authorized, the host shall make a private copy of the executable and a journal durable. The package manager starts only after both are durable. The journal shall contain the format version, phase, executable path, copy path and former revision. The host shall update the phase before each effect. It shall remove the journal after the copy was removed or restored.

An update shall hold an exclusive lock for its executable. If a journal exists and the lock is free, then the update was interrupted. `ix doctor` and the update check shall report this without a change.

When the operator runs `ix update` after an interruption, the host shall verify the present executable first. If the verification passes, then the host shall remove the copy and the journal. If it fails, then the host shall restore the copy and report `update_rolled_back`. If the journal is unreadable or the copy is missing, then the host shall change nothing and report the exact path.

If the update cache is unreadable, then the host shall report it as unreadable and not as a missing check.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-206-AC-1 | Kill the updater after each phase. A later `ix doctor` reports the interruption and changes no file. | Test |
| FR-206-AC-2 | After a kill with a valid new executable, `ix update` keeps it and removes the copy and journal. After a kill with a broken executable, it restores the copy byte for byte. | Test |
| FR-206-AC-3 | A malformed journal, an unknown format and a missing copy each change no file and report the path. | Test |
| FR-206-AC-4 | A second update during a live one is refused and does not treat it as interrupted. | Test |
| FR-206-AC-5 | A malformed update cache is reported as unreadable. | Test |

## Dependencies

- [FR-139](./FR-139-prove-update-owner.md) proves the owner before any phase.
