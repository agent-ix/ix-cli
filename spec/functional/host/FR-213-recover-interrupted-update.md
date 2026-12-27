---
id: FR-213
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

When an update is authorized, the host shall make the private copy of [FR-141](./FR-141-restore-previous-binary.md) and a journal durable. The package manager starts only after both are durable. The journal is beside the executable and contains the format version, phase, executable path, copy path and former revision. The host shall update the phase before each effect. It shall remove the journal after the copy was removed or restored. After a failed restore, the journal and the copy stay.

An update shall hold an exclusive lock for its executable. If a journal exists in any phase and the lock is free, then the update was interrupted. `ix doctor` and the explicit update check shall report the phase and the copy path without a change.

When the operator runs `ix update` after an interruption, the host shall resolve the journal before it proves the owner. It shall first read the revision of the present executable:

- If this is the former revision, then the host removes the copy and the journal. This also applies when the operator moved the copy back.
- If the executable passes the verification of FR-141, then the host keeps it and removes the copy and the journal.
- If the journal shows that the copy was still being prepared, then the updater did not touch the executable. The host shall keep the executable and remove the copy and the journal.
- If the journal shows that only the cleanup remained, then the installation was already verified or restored, and the copy can be incomplete. The host shall never restore it. It shall keep the installation and remove the copy and the journal.
- Otherwise the host shall restore the copy, report `update_rolled_back` as a failure and give the command that reinstalls the former revision.
- If the journal is unreadable, or the copy is needed and missing, then the host shall change nothing and report the exact path.

After recovery the command ends. The operator starts a new update with the owner that FR-139 then proves.

An executable that cannot start cannot run this recovery. The operator moves the private copy over it, as FR-141 describes. The host shall print the path of the copy before it starts the package manager. An explicit update prints it to stdout. An automatic installation prints it as a diagnostic, because it leaves stdout unchanged. If the path cannot be printed, then the host shall remove the copy and start no manager.

If the update cache is malformed, oversized or future-dated, then an explicit offline check shall report it as unreadable and not as a missing check. If the wall clock is before the Unix epoch, then the host shall skip automatic checks and an explicit offline check shall report the clock as unusable. Automatic work reports neither state. As [FR-142](./FR-142-cached-update-notices.md) requires, it treats an unreadable record as absent, and a fresh lookup then replaces the record.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-213-AC-1 | Kill the updater in each phase, including verification and restore, with an executable that can start. A later `ix doctor` reports the phase and copy path and changes no file. | Test |
| FR-213-AC-2 | After a kill, a present executable that passes verification stays, and the copy and journal are removed. One that starts but has another revision or no matching receipt is replaced by the copy byte for byte, although its owner is unconfirmed, and the command fails with `update_rolled_back`. An executable that was replaced while the copy was being prepared stays. An installation whose update was in its cleanup stays, even if it cannot be verified and the copy is incomplete. Zero manager calls occur. | Test |
| FR-213-AC-3 | A malformed journal, an unknown format and a needed copy that is missing each change no file and report the path. | Test |
| FR-213-AC-4 | A second update during a live one is refused and does not treat it as interrupted. | Test |
| FR-213-AC-5 | A malformed, an oversized and a future-dated cache are each reported as unreadable by `ix update --check --offline`. An eligible command with the same cache shows nothing from its contents and makes one lookup, which replaces the record. | Test |
| FR-213-AC-6 | With a wall clock before the epoch, an eligible command makes zero source calls, and `ix update --check --offline` reports the clock as unusable. | Test |
| FR-213-AC-7 | Replace the executable with one that cannot start, kill the updater, and move the copy whose path was printed over it. The next `ix update` removes the journal and makes zero manager calls. | Test |
| FR-213-AC-8 | An explicit update whose stdout is closed returns `update_failed` with a remedy that names the output. It makes zero manager calls and leaves no copy and no journal. An automatic installation prints the path of the copy as a diagnostic before its result. | Test |

## Dependencies

- [FR-139](./FR-139-prove-update-owner.md) proves the owner before any phase.
