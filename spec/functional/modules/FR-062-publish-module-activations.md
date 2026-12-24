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
and lock, and validates the full resulting contribution registry and exact
same-scope dependency closure. If more than one scope contributes to the
invocation's registry, then the writer shall serialize registry collision checks
and publication across those scopes. The read and write boundaries for trust are defined by
[receipt leases and revocation](./FR-064-authorize-module-use.md).

| From | Trigger and guard | To | Effect |
|---|---|---|---|
| `Admitted` | Install an admitted candidate under current trust, with operator approval of the exact action, scope and lock. Every dependency to be installed is admitted or already present as a matching verified receipt. | `Installed` | Publish sealed content and receipts for the complete candidate set. Available receipts may be listed. Existing active bindings are preserved. |
| `Installed` | Activate explicitly under current trust and exact approval after checking the candidate registry, platform, dependency closure and namespace owners. | `Active` | Publish the full set of command, server, profile, element and bundle bindings together. Assign a fresh activation ID to each new or replaced binding. |
| `Active` plus replacement `Installed` | Upgrade with a valid activation request for the replacement. | Replacement `Active`, previous `Installed` | Switch the exact changed bindings atomically. Keep the previous receipts available for explicit rollback. |
| Retained `Installed`, with or without a current `Active` | Roll back to explicitly selected prior receipts after revalidating their exact content, current trust, compatibility, approval, dependencies and ownership. | Selected receipts `Active` | Publish through the same activation boundary with fresh IDs even for formerly active bytes. Never restore a previous grant. |
| `Installed` or `Active` | Uninstall exact scoped receipts. The resulting active closure must remain satisfiable without substituting a dependency or selecting a fallback version. | Selected receipts removed from scope | Remove their bindings and availability atomically. A durable active binding can never reference a removed receipt. |
| Any committed generation | An identical install request selects bindings already active with matching, currently authorized receipts and the requested closure. | Same generation | Return the current result without republishing or changing activation IDs. Explicit rollback still creates a fresh activation. |

If the requested scope or approval is absent or mismatched, then the
marketplace shall return `approval_required`; a project lock alone is
insufficient. If active dependants would lose an exact required dependency,
then the marketplace shall return `dependency_in_use`. If the selected
receipt is absent, then rollback shall return `receipt_missing`. An
uninstall retry for an already removed receipt reports absence with zero
writes. If the resulting registry or dependency closure fails validation,
then the marketplace shall return `activation_rejected` with its typed
cause. All these refusals preserve the current active set.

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
| FR-062-AC-5 | Rollback to a missing, revoked, damaged, incompatible or conflicting target returns the corresponding failure and retains the current active set. | Test |
| FR-062-AC-6 | Removing a dependency of a retained active binding returns `dependency_in_use` without mutation. Removing an unneeded receipt removes its bindings without activating a different version. Repeating removal changes no generation. | Test |
| FR-062-AC-7 | Install, list, link, rollback, uninstall and recovery produce zero child, deployment, apply or scaffold calls and leave sentinel legacy and downstream state byte-identical. An explicit selection obtains the pinned contribution from the active receipt. | Test |
| FR-062-AC-8 | Pause two writers that propose the same route root in scopes visible to one registry. Release the writers in a fixed order. The registry exposes the winning route owner and rejects the conflicting activation. | Test |

## Dependencies

- [Marketplace and activation policy](../../architecture/ADR-001-rust-ix-host.md)
- [Installation, upgrade, uninstall and rollback implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Publication ordering and isolation verification](https://linear.app/agent-ix/issue/AGE-2359)
