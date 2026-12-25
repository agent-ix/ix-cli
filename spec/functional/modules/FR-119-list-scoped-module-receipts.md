---
id: FR-119
title: "List scoped module receipts"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-063"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
---

# List scoped module receipts

## Description

When the operator invokes `ix modules`, the Rust host shall report the
retained receipts in the selected scope from a single committed generation.

## Behavior

The host shall reserve the `modules` command root. Scope selection uses
the [lifecycle scope rules](./FR-115-module-lifecycle-commands.md).
Reports include the qualified module, source, version, platform, digest
and exact receipt ID, with a stable ordering by qualified module and
receipt ID. They distinguish installed inactive receipts and the receipt
selected by an activation. A selected receipt also reports the activation
ID and whether it can currently be used. If current trust or artifact
checks disqualify an activation, then the report shall show its typed
reason and mark it ineligible.

A never-enrolled scope lists no receipts. A surviving intent returns
`publication_uncertain` and identifies `ix modules repair` as the
[explicit recovery command](./FR-063-recover-module-publication.md).
Malformed or inaccessible committed state returns
the applicable [state error](./FR-063-recover-module-publication.md).
Listing shall perform zero execution, credential lookups, publication,
recovery writes or remote I/O. Human and machine results expose the same
receipt and activation facts without disclosing secrets.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-119-AC-1 | List an active receipt and a retained inactive version. Human and machine results identify the same exact IDs and selection, and another canonical project has no rows for these receipts. | Test |
| FR-119-AC-2 | List after trust revocation and after verified content becomes unavailable. Reports distinguish the selected receipt from an eligible activation and show `trust_denied` and `artifact_mismatch`, respectively. Listing performs zero credential and remote calls. | Test |
| FR-119-AC-3 | Compare a never-enrolled scope, a surviving intent and malformed committed state. Listing respectively returns an empty result, `publication_uncertain` with the repair command, and `state_invalid`. Each scope is byte-for-byte unchanged. When the state root is inaccessible, listing and repair return `storage_unavailable`. | Test |

## Dependencies

- [Module lifecycle scope selection](./FR-115-module-lifecycle-commands.md)
- [Recoverable scope generations](./FR-063-recover-module-publication.md)
- [Current module authority](./FR-064-authorize-module-use.md)
