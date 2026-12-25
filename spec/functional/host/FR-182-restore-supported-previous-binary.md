---
id: FR-182
title: "Restore the supported previous binary over a candidate"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Restore the supported previous binary over a candidate

## Description

When the operator rolls back an installed candidate, the candidate tool shall replace it with the supported previous binary only after that binary has read the operator's current state.

## Behavior

- The tool shall refuse an installed file whose digest is not the candidate record's binary digest. A legacy or unrelated executable is therefore never replaced.
- The tool shall refuse a previous binary whose reported revision is not the recorded previous revision or whose source is not clean.
- The tool shall run the previous binary's read-only commands against the selected configuration root: the configuration check, and, when the root holds module state, the module and authority listings. It shall pass the operator's environment.
- If any of those commands fails, then the tool shall report the failing command and leave the installed candidate and the state unchanged.
- Otherwise it shall replace the installed binary atomically, resolving a link to the file it names.
- The check covers user scope. Project-scope state is read by the previous binary only when the operator runs the rollback in that project.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-182-AC-1 | A supported previous binary that reads the state replaces the candidate, and the installed bytes are the previous binary's. | Test |
| FR-182-AC-2 | State that the previous binary cannot read refuses the rollback with the failing command, and the candidate and state are byte-for-byte unchanged. | Test |
| FR-182-AC-3 | An installed file that is not the candidate and a previous binary with another revision are each refused without a write. | Test |

## Dependencies

- [Native candidates, update ownership and parity evidence](./FR-057-distribution-update-and-parity.md)
- [Persisted module state](../modules/FR-060-scoped-module-receipts.md)
