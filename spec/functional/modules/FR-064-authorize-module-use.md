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
receipt closure and exact admitted contribution. Each dependency must have
an eligible current activation for the pinned receipt ID in that scope.
An executable launch verifies that
the discovered manifest and entrypoint come from the receipt's verified
artifact and obtains an immutable artifact pin that protects the selected
entrypoint through spawn. A caller cannot replace the pin with a path lookup.
Keep the artifact pin for as long as execution can access the artifact.

The host shall hold a short authorization lease from the final authorization
check through operation start. This orders starts against publication,
replacement, removal and revocation. Operation start means spawning the
executable, starting the explicit consumer with the pinned contribution, or
completing the broker's credential lookup and initiating provider dispatch.
Release authorization once the action starts. A plan or queued consumer
must obtain current authorization at apply or staging, before credentials
or mutation. The artifact pin can outlive authorization through child exit
or the consumer's use of the artifact. Every broker request, including one
from a running child, rechecks the current binding and exact `OperationGrant`
before any credential lookup. Grant identity and operation restrictions follow
[ADR-001](../../architecture/ADR-001-rust-ix-host.md).

When the operator revokes artifact trust, the trust store shall durably invalidate
every `TrustAuthorizationId` that matches the selected source, publisher or artifact.

Revocation is ordered with operation start and activation publication
across every affected scope. At start, compare the entire activation's
persisted trust authorization set against the current persisted trust
policy. A missing or revoked authorization makes that activation
ineligible, including when it belongs to a dependency.

The [authority record](./FR-130-persist-operator-authority.md) persists trust
decisions and grants. [Installed dispatch](./FR-131-dispatch-installed-modules.md)
applies the lease to every module command.

When the operator restores artifact trust, the trust store shall issue
a new authorization ID and preserve the invalidation of the old ID.
Previously committed activations keep their
original authorization references across restarts and remain ineligible.
Explicitly approved activation revalidates the retained receipts under
current trust, binds the new authorizations and creates fresh activation
IDs. A grant bound to an earlier module activation remains invalid.
Unrelated trust bindings retain their eligibility. Revocation leaves
already-started work subject to its existing completion and cancellation contract. It conveys no right
to start another brokered operation from that work. Revoking an individual
operation grant denies later requests using that grant and preserves the
artifact's trust and activation.

| Condition at start | Stable code and effect |
|---|---|
| Exact known contribution has an installed receipt and no active binding | `module_inactive`. Report the lifecycle action needed to activate it. |
| Selected receipt or activation was superseded or removed | `activation_stale`. Deny the request with no fallback. |
| Operator trust is absent or a required authorization was revoked | `trust_denied`. Deny the request and indicate the affected trust binding. |
| Artifact or entrypoint cannot match the verified reference | `artifact_mismatch`. Deny the request and identify the inactive or damaged installation. |
| Broker grant is missing, stale, or mismatches any binding or operation | `capability_denied`. Deny before lookup or provider dispatch. |
| A publication intent affects the selected scope | `publication_uncertain`. Deny until recovery confirms the durable generation. |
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
| FR-064-AC-4 | Start a child before revocation and verify its next broker request fails before lookup. Reopen the persisted trust and scope stores in a new process and deny the old activation and grant. Restore trust, reopen both stores again and assert the old activation and grant are still denied before spawn or lookup, including for an activation that used the revoked authorization through a dependency. After explicit approved activation commits with fresh IDs, reject the old grant and accept a fresh matching grant. | Test |
| FR-064-AC-5 | Pass a prior approval, a receipt or a cached route without the current matching lease to an executable, broker and pinned contribution consumer. Each fails before a child, provider, credential or deployment call. | Test |
| FR-064-AC-6 | Allow one request from a structured child to start provider dispatch, then revoke only its grant while the child and dispatched operation remain alive. The revocation completes, the started operation can finish, and the child's next request returns `capability_denied` with zero additional credential lookups or provider calls. The artifact remains eligible for a new launch. | Test |
| FR-064-AC-7 | Rotate a dependency's trust authorization after revocation. A valid new authorization for its bytes leaves the stale dependency activation ineligible. Reactivating only the dependant returns `trust_denied` and publishes nothing. Explicitly selecting both pinned receipts installs fresh activation IDs and permits a newly selected binding. | Test |

## Dependencies

- [Host process and broker policy](../../architecture/ADR-001-rust-ix-host.md)
- [Host dispatch and SDK implementation](https://linear.app/agent-ix/issue/AGE-2343)
- [Receipt lease and revocation implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Concurrency and privilege verification](https://linear.app/agent-ix/issue/AGE-2359)
