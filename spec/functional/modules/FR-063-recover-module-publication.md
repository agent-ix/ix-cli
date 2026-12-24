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

### Scope enrollment

When the operator first writes to an approved scope, the marketplace shall
make an empty genesis generation and its authoritative reference durable
before publishing the scope's independent enrollment record. The enrollment
record binds the canonical scope to its store and remains after the last
receipt is removed. Before publishing a receipt or activation, the writer
shall establish that enrollment is durable. Under the root-wide publication
guard, no enrollment and no reference, or no enrollment and only a valid
empty genesis reference, denotes a never-enrolled scope. A lifecycle writer
can finish enrollment from a valid genesis. An enrolled scope with a missing
reference, or an unenrolled scope with a non-genesis reference, returns
`state_invalid`.

### Publication and recovery

The marketplace shall durably seal every referenced artifact, receipt and
complete successor generation before recording a publication intent. The
intent names the scope and both the predecessor and successor generation
IDs. The writer uses the exclusive side of a cross-process publication gate
for the scope from intent through outcome. The intent is durable before
the writer replaces the authoritative reference. After atomic replacement,
make the reference durable before retiring the intent. Report success only
after durable publication and retirement. If the selected storage cannot
provide these guarantees, then the marketplace shall refuse mutation with
`storage_unavailable`.

Readers, including authorization checks in freshly started processes,
shall take the read side of that gate when selecting a generation. A
remaining intent means `publication_uncertain`, even when the reference
already names the successor. If a previous writer left an intent, then
explicit recovery under the exclusive gate shall validate the authoritative
reference against the intent and verify the complete generation and its
references. Recovery makes the observed authoritative reference durable
before retiring the intent. An invalid reference or intent returns
`state_invalid`. A failed recovery durability step leaves the intent in
place and continues to return `publication_uncertain`. The pending intent
keeps both generations reachable for recovery and cleanup. Recovery never
substitutes the other generation from the intent.

| Boundary | Cancellation, failure or restart | Observable result |
|---|---|---|
| Staging, verification or admission | Cancellation or failure before receipt publication | Terminate owned staging work. Leave the prior generation authoritative and return `operation_cancelled` or the failure's typed code. Unreferenced staged data is eligible for cleanup. |
| Prepared receipts, before intent publication | Crash or injected write failure | A fresh reader selects the previous durable generation. Prepared receipt records and staged artifacts confer no install or activation authority. |
| Receipt generation committed, before activation intent | Cancellation, failure or crash | Newly published receipts can remain installed and inactive. The old active set is preserved. Recovery can list those receipts but performs no implicit activation. A new request rechecks scope, approval, integrity, compatibility and trust before using them. |
| Intent durable, reference durability unconfirmed | Interrupted or failed publication whose outcome cannot be established | Report `publication_uncertain` if the process can return. Refuse use until recovery confirms durability of the complete generation named by the authoritative reference and retires the intent. Never replay or issue compensating rollback. |
| Reference durable, before result delivery | Cancellation or crash | Preserve the committed generation. If the process can return after retiring the intent, report the committed phase. When an intent remains, recovery confirms the already durable reference before releasing readers. |
| Post-commit cleanup | Cancellation, failure or crash | Cleanup can be retried. The committed state and its activation IDs remain authoritative. |

The marketplace shall honor cancellation up to entry into the atomic commit
boundary.

While publication is in progress after the intent is written, the
marketplace shall finish or report uncertain publication before returning.
Cancellation before that boundary stops owned work and prevents
publication. An external crash can interrupt the boundary at any point,
including after commit and before replying.

When reopening a scope, the marketplace shall read and validate the
enrollment, authoritative generation reference and records. If committed
state is corrupt, missing, unsupported or inaccessible, then the
marketplace shall fail closed for affected bindings with `state_invalid`
or `storage_unavailable`.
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
| FR-063-AC-1 | Inject failures and reopen from a fresh reader after staging and after flushing prepared records, before recording a receipt publication intent. Each reader sees the old generation. Abandoned data is unreachable from the registry. | Test |
| FR-063-AC-2 | Inject interruption after receipt commit but before recording the activation intent. An old route remains bound to its previous receipt. The new receipt is listable as inactive. Restart performs zero activations. | Test |
| FR-063-AC-3 | Fail the durability step after reference replacement and exit the writer. A fresh process sees `publication_uncertain` and exposes no affected bindings despite the visible successor reference. Recovery with a second durability failure still refuses new use. For fixtures where the predecessor or successor reference survives the crash, successful recovery verifies and makes that exact reference durable before clearing the intent. Neither fixture replays or rolls back the write. | Test |
| FR-063-AC-4 | Cancel at a controlled boundary before recording the activation intent and again after a durable activation but before result delivery. The first request reports cancellation without switching the active set. The second preserves and reports the committed activation. Retry the identical install and observe the same activation ID. | Test |
| FR-063-AC-5 | Compare a first-use scope and an enrolled scope whose last receipt was removed. A missing reference in the enrolled scope returns `state_invalid`, while the never-enrolled scope reads empty and can initialize on explicit mutation. Interrupt enrollment after durable genesis but before enrollment and verify the next mutation can finish it. Unsupported, malformed, inaccessible and missing-artifact fixtures fail with their typed errors and leave built-ins usable. Read-only help and completion cause no repair or remote I/O. | Test |
| FR-063-AC-6 | Interrupt cleanup while an invocation holds a lease and while a receipt is retained for rollback. A subsequent cleanup run preserves both referenced objects and may remove only the unreachable stage. | Test |

## Dependencies

- [Interrupted install implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Fault injection and bounded recovery verification](https://linear.app/agent-ix/issue/AGE-2359)
