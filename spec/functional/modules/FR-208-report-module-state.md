---
id: FR-208
title: "Report the lifecycle state of each module receipt"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-119"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-062"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-004"
    type: references
---

# Report the lifecycle state of each module receipt

## Description

When the operator lists modules, the marketplace shall report one lifecycle state for each retained receipt: `installed`, `active` or `superseded`.

## Behavior

When an activation replaces another receipt of the same module, the marketplace shall record in the same generation that the former receipt is superseded. A receipt that was never active shall stay `installed`.

When a rollback activates a superseded receipt, the marketplace shall record it as `active` and the replaced receipt as `superseded`.

The listing shall report ineligibility beside the state, with its lifecycle code. Ineligibility shall not change the state.

The record shall use a new state format version. If a generation has the former format, then the listing shall report an inactive receipt as `unknown` with the reason `history_unrecorded`. The next publication shall write the new format and keep that reason until the receipt is activated. If a binary reads an unsupported format version, then it shall return `state_invalid` and write nothing.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-208-AC-1 | Install one version without activation, activate it, then activate a second version. The listings report `installed`, then `active`, then `superseded` and `active`. | Test |
| FR-208-AC-2 | Roll back to the first version. The states swap in one generation. Interrupt the publication at each `FailurePoint`. A fresh reader sees both former states, both new states or `publication_uncertain`. | Test |
| FR-208-AC-3 | Revoke trust of the active receipt. The listing keeps `active` and adds the refusal code. | Test |
| FR-208-AC-4 | Read a former-format generation with an inactive receipt. The listing reports `unknown` with `history_unrecorded`. A later activation reports `active`. | Test |
| FR-208-AC-5 | Read a generation of an unsupported format. The command returns `state_invalid` and the store bytes are unchanged. | Test |

## Dependencies

- [FR-062](./FR-062-publish-module-activations.md) owns the transitions.
- [FR-063](./FR-063-recover-module-publication.md) owns publication and recovery.
