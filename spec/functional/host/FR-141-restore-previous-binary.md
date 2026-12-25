---
id: FR-141
title: "Restore the previous binary after a failed update"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-139"
    type: requires
---

# Restore the previous binary after a failed update

## Description

When the owner's manager replaces the Rust IX binary, the host shall keep the previous binary until the replacement is verified.

## Behavior

- When it is about to start the manager, the host shall first copy the installed binary to a private file beside it. If the copy fails, then the host shall return `update_failed` without starting the manager.
- When the manager succeeds, the host shall verify the replacement: the receipt names the same package and unpinned source, the installed binary answers `version --json` within ten seconds, and its source revision equals the receipt's commit. Version output writes no state, so verification leaves operator state readable by the previous binary.
- If verification fails, or the manager fails after it changed the installed binary, then the host shall atomically restore the previous binary and return `update_rolled_back` with the kit Internal outcome. The diagnostic names the reason and the Cargo command that reinstalls the previous commit and its receipt.
- If the restore fails, then the host shall keep the private copy and return `update_restore_failed` with its path.
- On Unix, a signal that would end the host shall not end it between the start of the private copy and the end of verification or restore. The manager still receives the terminal's signals. An interrupted manager is a failed manager: the binary is unchanged and the host returns `update_failed`, or the binary changed and the host restores it.
- A signal that no process can handle leaves the private copy, named `.ix-previous-*`, beside the installed binary. The operator can move it over the installed binary. If the installed binary can start, then `ix update` resolves the interruption under [FR-213](./FR-213-recover-interrupted-update.md).
- After a restore, the receipt names the rejected commit. The installation is therefore unconfirmed and receives no further update, automatic or explicit, until the operator reinstalls.
- When an update is verified, the host shall remove the private copy and report the command that returns to the previous commit. That command records a `rev` pin, which later updates honor.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-141-AC-1 | A replacement that cannot run, one that hangs, one with a different revision and one without a matching receipt each restore the previous binary byte-for-byte and return `update_rolled_back` with the reinstall command. | Test |
| FR-141-AC-2 | A manager that replaces the binary and then fails restores the previous binary. | Test |
| FR-141-AC-3 | A verified update leaves no private copy and reports the command that returns to the previous commit. | Test |
| FR-141-AC-4 | After a restore, the next update reports the manual action with zero manager calls. | Test |
| FR-141-AC-5 | When the private copy cannot be created, the host returns `update_failed` with zero manager calls. | Test |
| FR-141-AC-6 | When the restore fails, the private copy holds the previous binary, and the host returns `update_restore_failed` with the path of that copy. | Test |
| FR-141-AC-7 | An interrupt or termination signal to the host while the manager runs leaves the previous binary installed and no private copy. It returns `update_failed` before the replacement and `update_rolled_back` after it. | Test |

## Dependencies

- [Update owner](./FR-139-prove-update-owner.md)
- [Rollback of native candidates](./FR-057-distribution-update-and-parity.md)
