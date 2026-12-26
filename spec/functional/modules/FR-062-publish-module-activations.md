---
id: FR-062
title: "Publish module activations"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: requires
---

# Publish module activations

## Description

The marketplace shall serialize lifecycle writes by installation scope and
publish each change as one complete generation of that scope. Install and
activation are distinct transitions. An explicit install or link may request
both in a single command. The command reports activation success only after
both transitions are durable.

## Behavior

The writer shall validate the expected scope generation after obtaining the
scope writer lock. If the caller's plan is stale, then the marketplace shall
return `scope_changed` and require a new plan and any approval affected by the
change. Before publishing, the writer checks the exact planned scope, receipt
and lock, receipt-to-receipt dependency edges, and the applicable registries.
One invocation selects the user scope and at most one canonical project
scope for that root. When publishing a project change, the writer shall
validate the host reservations and the union of that project and user
bindings. When publishing a user change, the writer shall validate the
user registry and its union with every enrolled project registry at the
same root, including projects outside the invocation. A root-wide
cross-process publication guard covers scope enrollment, these checks and
publication. The marketplace shall acquire the root, scope and trust
guards in a fixed documented order wherever an operation needs more than
one. A collision returns `activation_rejected` with its typed cause.
If any required scope state cannot be validated, then the writer shall
fail closed with that scope's state error. Cross-scope validation compares
all committed route owners, including an activation whose trust has been
revoked. A project change need not check any other project. The read and
write boundaries for trust are defined by
[receipt leases and revocation](./FR-064-authorize-module-use.md).

| From | Trigger and guard | To | Effect |
|---|---|---|---|
| `Admitted` | Install an admitted candidate under current trust, with operator approval of the exact action, scope and lock. Every dependency to be installed is admitted or already present as a matching verified receipt. | `Installed` | Publish sealed content and receipts for the complete candidate set. Available receipts may be listed. Existing active bindings are preserved. |
| `Installed` | Activate explicitly under current trust and exact approval after checking the candidate registry, platform, exact dependency receipt closure and namespace owners. Every exact dependency receipt must be active in the resulting scope. | `Active` | Assign a fresh ID to each new or replaced module activation. Bind all command, server, profile, element and bundle contributions of that module to the same ID and publish them together. |
| `Active` plus replacement `Installed` | Upgrade with a valid activation request for the replacement. | Replacement `Active`, previous `Superseded` | Switch the exact changed bindings atomically. Keep the previous receipts available for explicit rollback. |
| Retained `Installed` or `Superseded`, with or without a current `Active` | Roll back to explicitly selected prior receipts after revalidating their exact content, current trust, compatibility, approval, dependencies and ownership. Each required dependency receipt must already be active or be explicitly selected in this rollback. | Selected receipts `Active`, replaced receipts `Superseded` | Publish through the same activation boundary with fresh IDs even for formerly active bytes. Never restore a previous grant. |
| `Installed`, `Active` or `Superseded` | Uninstall exact scoped receipts. Every receipt retained in the resulting scope must keep its exact dependency receipts. | Selected receipts removed from scope | Remove their bindings and availability atomically. A retained receipt or active binding can never reference a removed receipt. |
| Any committed generation | An identical install request selects bindings already active with matching, currently authorized receipts and the requested closure. | Same generation | Return the current result without republishing or changing activation IDs. Explicit rollback still creates a fresh activation. |

A `Superseded` receipt is retained like an `Installed` one and was active before.
[FR-208](./FR-208-report-module-state.md) owns its record and its listing.

If the requested scope or approval is absent or mismatched, then the
marketplace shall return `approval_required`; a project lock alone is
insufficient. If any retained receipt would lose an exact required
dependency, then the marketplace shall return `dependency_in_use`. The host adds
the bundles of a removed member to the selection first, as
[FR-187](../catalog/FR-187-starter-bundle.md) states. An
uninstall retry for an already removed receipt reports absence with zero
writes. If the resulting registry or dependency closure fails validation,
then the marketplace shall return `activation_rejected` with its typed
cause. All these refusals preserve the current active set.

| Cause | Condition |
|---|---|
| `reserved_route` | A proposed command route is reserved by the host. |
| `route_conflict` | Another module in the resulting scope, or a scope checked against it, owns a proposed command route. |
| `module_conflict` | The selection contains two receipts of one module. |
| `dependency_inactive` | An exact dependency receipt of a module active in the resulting scope would not be active. |

The host shall report a typed cause as the diagnostic's machine-readable
reason.

### Rollback rejection order

After validating the expected scope generation and explicit rollback
approval, the marketplace shall evaluate guards in this order. Each guard
checks the entire selected set and exact receipt closure before evaluating
the next guard. The first failing guard determines the result and leaves
the current generation unchanged.

| Order | Failing condition | Result |
|---|---|---|
| 1 | A selected receipt ID or its exact dependency receipt is unavailable in this scope. | `receipt_missing` |
| 2 | A selected receipt or dependency lacks current trust for its exact source, publisher and artifact identity, or an active dependency receipt outside the selection is bound to a [superseded trust authorization](./FR-064-authorize-module-use.md). | `trust_denied` |
| 3 | Required immutable artifact bytes, manifest or entrypoint are missing or differ from verified content. | `artifact_mismatch` |
| 4 | The target fails current host, platform, manifest version or protocol compatibility. | `incompatible_candidate` |
| 5 | The proposed registry conflicts with reservations or ownership, or cannot activate the exact dependency receipts without invalidating retained active modules. | `activation_rejected` with its typed cause |

The writer uses the stored exact-receipt edges for upgrade and rollback.
If any retained active module requires a dependency receipt different
from the one selected in the proposed activation set, then the
marketplace shall reject that activation. Selecting a new dependency
closure for a dependant requires a newly resolved receipt and explicit
approval of the changed activation set.

The marketplace shall mutate only its managed scope state under the
selected IX state or cache root. Install, list, link, rollback,
uninstall, and recovery operate on module state. They cannot deploy
a server, apply a profile or bundle, scaffold an element, or execute
a module. An explicit consuming action selects the pinned contribution
using the same scope and activation authority as executable dispatch.
Uninstall removes receipt availability and active bindings. Module
configuration and secrets are owned independently of receipt availability.
Legacy install paths, settings and downstream distributions receive zero
writes from these operations.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-062-AC-1 | A project lock alone, approval for another canonical scope, or approval for a different digest or action returns `approval_required`. No candidate receipt or active binding is published. | Test |
| FR-062-AC-2 | After receipt publication and before activation, a reader lists the candidate as installed and sees the old active set. A reader after activation sees matching new routes and data contributions under one generation. | Test |
| FR-062-AC-3 | Two writers start from one generation and race for the same scope lock. Hold the second at the writer boundary until the first commits. The second returns `scope_changed`, and neither its receipts nor its bindings appear. Different project scopes use distinct state. | Test |
| FR-062-AC-4 | Upgrade preserves exact historical receipts. Rollback to a still-trusted target creates fresh activation IDs, including when the fixture pins previously used bytes. An identical active install retry keeps its IDs and writes no generation. | Test |
| FR-062-AC-5 | Rollback fixtures for missing receipt, absent trust, damaged artifact, incompatibility and registry or closure conflict return `receipt_missing`, `trust_denied`, `artifact_mismatch`, `incompatible_candidate` and `activation_rejected`, respectively. A target both damaged and revoked returns `trust_denied`. An unselected active dependency that is damaged and bound to a superseded trust authorization also returns `trust_denied`. A rollback set with a missing selected receipt and a different damaged target returns `receipt_missing`. Each preserves the committed generation. | Test |
| FR-062-AC-6 | Removing a dependency of any retained receipt returns `dependency_in_use` without mutation, including after its dependant is inactive. Removing an unneeded receipt removes its bindings without activating another version. Repeating removal changes no generation. | Test |
| FR-062-AC-7 | Install, list, link, rollback, uninstall and recovery produce zero child, deployment, apply or scaffold calls and leave sentinel legacy and downstream state byte-identical. An explicit selection obtains the pinned contribution from the active receipt. | Test |
| FR-062-AC-8 | Race a project writer against a user writer invoked outside the project with the same route root. Run both serialized orders. The later activation returns `activation_rejected` with cause `route_conflict`, and composing the project registry exposes only the first owner. Independent projects may own the same route if neither conflicts with the user scope. | Test |
| FR-062-AC-9 | Two retained dependency receipts share an artifact identity but select different child receipts. Activating or rolling back the dependant with its selected receipt inactive and the alternate active returns `activation_rejected`. Publishing the full pinned closure succeeds. Uninstalling the pinned receipt returns `dependency_in_use` even when the alternate is available. | Test |
| FR-062-AC-10 | Activate a module with two commands and a data contribution, then replace that module. All three bindings share one ID per activation and switch together to a fresh ID. Both old command grants are denied, and a fresh grant for one command cannot authorize the other. An unaffected module keeps its ID and grants. | Test |
| FR-062-AC-11 | Activations that take a reserved route, take a route of another module in the scope, select two receipts of one module, or leave an exact dependency receipt inactive each return `activation_rejected` with the matching cause and preserve the active set. The host diagnostic carries the cause. | Test |

## Dependencies

- [Marketplace and activation policy](../../architecture/ADR-001-rust-ix-host.md)
- [Installation, upgrade, uninstall and rollback implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Publication ordering and isolation verification](https://linear.app/agent-ix/issue/AGE-2359)
