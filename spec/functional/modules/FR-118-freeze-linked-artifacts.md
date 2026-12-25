---
id: FR-118
title: "Freeze local module links before approval"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-115"
    type: requires
---

# Freeze local module links before approval

## Description

When an operator requests a development link, the marketplace shall bind
the link plan to a sealed snapshot of the selected content before asking
for approval.

## Behavior

The marketplace shall capture relative member paths, regular file bytes
and executable flags in canonical order. It shall calculate the snapshot
digest from those captured values and use the same snapshot for static
manifest admission, receipt creation and artifact pinning. Source
timestamps, enumeration order and source directory spelling do not enter
the digest. The link provenance records the operator-selected canonical
source directory separately from the immutable artifact reference.

The snapshot reader applies the path, file kind, entry and expanded-size
bounds in [verification](./FR-061-verify-and-admit-module-candidates.md).
It shall refuse entries that cannot be copied without following a link.
The captured snapshot has a distinct local trust binding. A catalog trust
decision for a publisher or module conveys no trust to content linked
from a development directory.

The link plan and receipt shall bind the canonical source directory and
snapshot digest to the exact local trust decision. Receipt reuse requires
matching canonical link provenance as well as matching artifact identity,
declarations and dependency receipts. Two canonical directories can share
sealed content bytes. Each requires its own trust authorization and receipt.
Revoking one directory's authorization leaves the other directory's
authorization eligible.

External members of a linked module require an exact scoped dependency
selection. The proposed plan includes the linked artifact and every
selected dependency in one lock. A later explicit link resolves, approves
and verifies the new snapshot before publishing an activation.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-118-AC-1 | Canonical aliases and fixtures with identical paths, bytes and executable flags but different timestamps and enumeration order produce equal snapshot digests. Changing a path, file byte or executable flag changes the digest. | Test |
| FR-118-AC-2 | Change the source after the link plan is shown and before approval. Installation and later use read only the captured approved snapshot. A new link request captures the changed bytes and requires a new approval. | Test |
| FR-118-AC-3 | A linked module with an external member and no exact dependency selection cannot publish. A matching approved lock with the exact external member can publish. A catalog-only trust grant cannot authorize the link. | Test |
| FR-118-AC-4 | Link identical snapshots from two distinct canonical directories with separate approvals. The digests match and the receipts record distinct provenance and trust authorizations. Revoke the first authorization. An attempted rollback to the first receipt returns `trust_denied`, and the second activation remains eligible. | Test |

## Dependencies

- [Candidate verification and admission](./FR-061-verify-and-admit-module-candidates.md)
- [Exact lifecycle approval](./FR-115-module-lifecycle-commands.md)
