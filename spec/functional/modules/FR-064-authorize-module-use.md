---
id: FR-064
title: "Authorize module use"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-062"
    type: requires
---

# Authorize module use

## Description

The host shall require a current receipt lease before dispatching an executable,
selecting a pinned contribution for use, or starting a brokered operation.
A request whose binding is stale, untrusted or inconsistent fails before
starting the action or looking up a credential.

## Behavior

When starting a module action, the marketplace shall match the selected
binding against the current scope, receipt, activation ID, pinned dependency
closure and exact admitted contribution. An executable launch verifies that
the discovered manifest and entrypoint come from the receipt's verified
artifact and obtains an immutable artifact pin that protects the selected
entrypoint through spawn. A caller cannot replace the pin with a path lookup.
Keep the artifact pin for as long as execution can access the artifact.

The host shall serialize the final authorization and operation start against
publication, replacement, removal and trust revocation. The start boundary
is spawn for an executable, handing off a pinned contribution to its
explicit consumer, or the broker's authorized operation start including
credential lookup. The lifetime pin required for safe reads does not
reserve permission for later operations or block a subsequent lifecycle
write. Every broker request, including one from a running child, rechecks
the current binding and its exact `OperationGrant` before any credential
lookup. Grant identity and operation restrictions follow
[ADR-001](../../architecture/ADR-001-rust-ix-host.md).

The operator-owned trust store shall durably revoke the matching authorizations
when the operator revokes a source, publisher or artifact. Revocation is
ordered with operation start and activation publication across every affected
scope. After revocation commits, new uses of matching activations and active
bindings that require those authorizations fail, including starts against
previously read registry snapshots. Retained receipts record installation
history. A revoked activation stays ineligible and its grants stay invalid
if trust is later restored. Restoring trust enables explicit revalidation
and fresh activation. Revocation leaves already-started work subject to
its existing completion and cancellation contract. It conveys no right
to start another brokered operation from that work.

| Condition at start | Stable code and effect |
|---|---|
| Exact known contribution has an installed receipt and no active binding | `module_inactive`. Report the lifecycle action needed to activate it. |
| Selected receipt or activation was superseded or removed | `activation_stale`. Deny the request with no fallback. |
| Operator trust is absent or a required authorization was revoked | `trust_denied`. Deny the request and indicate the affected trust binding. |
| Artifact or entrypoint cannot match the verified reference | `artifact_mismatch`. Deny the request and identify the inactive or damaged installation. |
| Broker grant is missing, stale, or mismatches any binding or operation | `capability_denied`. Deny before lookup or provider dispatch. |
| Current authority cannot be validated because required state is malformed or inaccessible | `state_invalid` or `storage_unavailable`. Fail closed. |

These are typed failures independent of human text. Malformed request
arguments use the host's Invalid outcome. Policy refusals and unavailable
prerequisites use Refused, and invariant or publication failures use
Internal, through the host's kit outcome mapping. Cancellation uses the
host cancellation contract. Diagnostics carry the operation, phase and
safe identifiers without credential material. Root help and completion
consume only the static eligible registry. They do not start tools, probe
credentials, mutate state, or refresh remote data.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-064-AC-1 | Attempt an exact invocation from a previously captured binding after upgrade or removal. The host returns `activation_stale` with zero child starts. An installed inactive candidate returns `module_inactive`. | Test |
| FR-064-AC-2 | Replace candidate bytes between discovery and lease acquisition. The host rejects with `artifact_mismatch` before spawn. Race a writer against a pinned, authorized launch and assert the launch uses that exact artifact or is rejected before spawn. | Test |
| FR-064-AC-3 | Hold a dispatch and a broker request immediately before their final authorization boundaries. Commit trust revocation and release the requests. Assert `trust_denied`, zero spawns and credential lookups, and omission from static discovery, including for a dependent binding and another affected scope. | Test |
| FR-064-AC-4 | Start a child before revocation. Its next broker request fails before lookup. Restore trust and retry its old binding and grant, then explicitly reactivate. The new activation accepts only a fresh matching grant. | Test |
| FR-064-AC-5 | Pass a prior approval, a receipt or a cached route without the current matching lease to an executable, broker and pinned contribution consumer. Each fails before a child, provider, credential or deployment call. | Test |

## Dependencies

- [Host process and broker policy](../../architecture/ADR-001-rust-ix-host.md)
- [Host dispatch and SDK implementation](https://linear.app/agent-ix/issue/AGE-2343)
- [Receipt lease and revocation implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Concurrency and privilege verification](https://linear.app/agent-ix/issue/AGE-2359)
