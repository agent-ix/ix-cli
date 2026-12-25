---
id: FR-117
title: "Bind admitted contributions to the exact lock"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-086"
    type: requires
---

# Bind admitted contributions to the exact lock

## Description

When preparing a receipt, the marketplace shall compare the canonical
contribution declarations admitted from its verified artifact with the
declarations pinned in its resolution lock.

## Behavior

The comparison uses canonical contribution kinds, names and membership.
Check the whole proposed closure, including existing retained receipts
selected by the lock. Each external member must name a contribution on
the exact dependency receipt selected for that module by the lock. If the
artifact adds, removes, renames or changes a locked contribution or
member, then the marketplace shall return `admission_rejected` with a
typed lock mismatch cause. This refusal publishes no part of the
candidate closure.

The host supplies the immutable artifact and validated host context to
the canonical [module admission contract](ix://agent-ix/ix-module/FR-001).
If that contract is unavailable, then the marketplace shall return
`admission_unavailable` for an operation requiring admission. A stored
manifest, catalog description or filesystem path supplies no substitute
admission or authority to start work.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-117-AC-1 | An admitted declaration set in different order matches the lock and all of its external members bind to their exact selected receipts. No executable starts during comparison. | Test |
| FR-117-AC-2 | Fixture manifests with an extra command, missing server or changed external member each return a typed lock mismatch and publish zero receipts, even if all artifact digests and module identities match. | Test |
| FR-117-AC-3 | Without the canonical admission adapter, an otherwise valid candidate returns `admission_unavailable` and publishes neither a receipt nor a binding. Built-in commands remain available. | Test |

## Dependencies

- [Module admission](./FR-061-verify-and-admit-module-candidates.md)
- [Exact lock validation](../catalog/FR-086-scoped-resolution-lockfiles.md)
