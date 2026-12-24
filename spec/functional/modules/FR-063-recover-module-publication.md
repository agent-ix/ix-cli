---
id: FR-063
title: "Recover module publication"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-062"
    type: requires
---

# Recover module publication

## Description

The marketplace shall recover each scope from its authoritative durable
generation after interrupted staging or publication. Readers see either the
previous committed generation or its complete successor.

## Behavior

The marketplace shall durably seal every referenced artifact and receipt
before committing a generation that names it. A generation contains a
consistent installed set and active binding map. Prepare and validate the
complete generation outside reader view. Publish it by one atomic change
to the authoritative generation reference under the scope writer lock.
Complete the applicable durability step before releasing readers to use
the new generation or reporting the operation committed. If that guarantee
is unavailable for the selected storage, then the marketplace shall refuse
mutation with `storage_unavailable`.

| Boundary | Cancellation, failure or restart | Observable result |
|---|---|---|
| Staging, verification or admission | Cancellation or failure before receipt publication | Terminate owned staging work. Leave the prior generation authoritative and return `operation_cancelled` or the failure's typed code. Unreferenced staged data is eligible for cleanup. |
| Prepared receipts, before generation replacement | Crash or injected write failure | A fresh reader selects the previous durable generation. Prepared receipt records and staged artifacts that it cannot reach convey no install or activation authority. |
| Receipt generation committed, before activation commit | Cancellation, failure or crash | Newly published receipts can remain installed and inactive. The old active set is preserved. Recovery can list those receipts but performs no implicit activation. A new request rechecks scope, approval, integrity, compatibility and trust before using them. |
| Generation reference replacement with durability unconfirmed | Interrupted or failed publication whose outcome cannot be established | Report `publication_uncertain` if the process can return. Reopen and use the complete generation named by the durable reference after recovery. Never replay the write or issue compensating rollback from the uncertain result alone. |
| Generation durably committed, before result delivery | Cancellation or crash | Preserve the committed change. If the process can return, report the actual committed phase. A new process reads the committed result even if the earlier caller received no response. |
| Post-commit cleanup | Cancellation, failure or crash | Cleanup can be retried. The committed state and its activation IDs remain authoritative. |

The marketplace shall honor cancellation up to entry into the atomic commit
boundary.

While the publication is in progress, the marketplace shall resolve the publication
result before reporting cancellation or success. Pre-commit cancellation stops owned work and prevents subsequent
publication. An external crash can interrupt the boundary at any point,
including after commit and before replying.

When reopening a scope, the marketplace shall read and validate the
authoritative generation reference and its records. A never-published
scope starts with an empty registry. Once a scope has published, a missing
authoritative reference is invalid state. If a committed reference or
record is missing, corrupt, unsupported or inaccessible, then the
marketplace shall fail closed for affected bindings with `state_invalid`
or `storage_unavailable`. If durability remains uncertain, then the
marketplace shall refuse affected operations with `publication_uncertain`
until recovery establishes the durable reference.
A valid record whose content is missing or changed fails with
`artifact_mismatch` at use. Recovery never promotes a temporary file,
orphan receipt or older retained activation in response to missing or
corrupt state. Static discovery reports unhealthy modules only from known
validated metadata and omits their contributions from help and completion.
Built-in and unaffected scope lookups continue independently.

Recovery writes run only on an explicit lifecycle mutation or repair path
under the same scope writer lock. Pure reads can diagnose abandoned
staging without modifying it. Recovery may discard unreachable staging and
reclaim retired content only after proving no durable receipt, rollback
history or live artifact lease references it. Cleanup never unlinks content
needed by an in-flight command and never treats an unknown owner as an
abandoned writer.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-063-AC-1 | Inject failures and reopen from a fresh reader after staging, after flushing prepared records and before receipt publication. Each reader sees the old generation. Abandoned data is unreachable from the registry. | Test |
| FR-063-AC-2 | Inject interruption after receipt commit but before activation replacement. An old route remains bound to its previous receipt. The new receipt is listable as inactive. Restart performs zero activations. | Test |
| FR-063-AC-3 | Interrupt at the publication durability boundary with fixtures for each allowed durable outcome. Reopening selects exactly the generation named by the durable reference, with all references intact. Returning a publication-uncertain error triggers no replay or rollback. | Test |
| FR-063-AC-4 | Cancel at a controlled boundary before activation commit and again after a durable activation but before result delivery. The first request reports cancellation without switching the active set. The second preserves and reports the committed activation. Retry the identical install and observe the same activation ID. | Test |
| FR-063-AC-5 | Seed unsupported, malformed and inaccessible committed states, remove a previously published scope's reference, and separately remove an active artifact. Each returns its typed failure, leaves staged and historical records inactive, and leaves unrelated built-ins usable. Read-only help and completion cause no repair or remote I/O. | Test |
| FR-063-AC-6 | Interrupt cleanup while an invocation holds a lease and while a receipt is retained for rollback. A subsequent cleanup run preserves both referenced objects and may remove only the unreachable stage. | Test |

## Dependencies

- [Interrupted install implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Fault injection and bounded recovery verification](https://linear.app/agent-ix/issue/AGE-2359)
