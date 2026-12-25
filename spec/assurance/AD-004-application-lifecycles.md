---
id: AD-004
title: "Application lifecycles, events and contracts"
type: ArchitectureDescription
status: proposed
owner: "IX CLI architecture"
system: "Agent IX CLI"
relationships:
  - target: "ix://agent-ix/ix-cli/spec/architecture/ADR-004"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-001"
    type: references
---

# Application lifecycles, events and contracts

## System Boundary

This description covers every stateful lifecycle of the Rust `ix` application. It defines states, transitions, guards, recovery, events, shared types, effect traits and error codes. [ADR-004](../architecture/ADR-004-explicit-lifecycles.md) gives the rules. [AD-001](./AD-001-ix-application.md) keeps crate ownership, trust and distribution.

The target is stated in the present tense. [The gap list](#gap-list) states where the code at `d417639` differs. Existing functional requirements keep their authority. A new or changed rule has its own requirement, listed under [requirements](#requirements).

Module, cluster, release, identity, tunnel, secret store and self-update are lifecycles. Configuration edits, catalog reads, element scaffolding and authoring are single transactions. They have results and error codes, but no retained state between invocations.

## Views

In the transition tables, *Guard* lists what must hold before the change. *Failure* states the state after a failed attempt.

### Module lifecycle

`ix-marketplace` owns this lifecycle. The subject is one receipt in one `InstallScope`.

```text
Discovered -> Verified -> Installed -> Active <-> Superseded
                              |          |            |
                              +----------+------------+--> Removed
```

| State | Evidence |
|---|---|
| `Discovered` | A resolution lock or a captured link names the exact artifact. No receipt exists. |
| `Verified` | The artifact is staged, sealed, digest-checked and admitted in private storage. |
| `Installed` | The authoritative generation holds the receipt. It was never active. |
| `Active` | An activation in the authoritative generation selects the receipt. |
| `Superseded` | The generation holds the receipt, a former activation selected it, and none does now. |
| `Removed` | The authoritative generation no longer holds the receipt. This state is final. Its ID is never reused. |

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| none | `Discovered` | Resolve. The release metadata and the dependency closure are exact. | No change. |
| `Discovered` | `Verified` | Approved plan, current trust, bounded download, matching digest, static admission. | Staging is dropped. The scope generation is unchanged. |
| `Verified` | `Installed` | Writer lock, unchanged predecessor generation, trust checked again. | Before the intent: unchanged. After it: see publication. |
| `Installed` | `Active` | Active dependency closure, no reserved or conflicting root, current trust. | The receipt stays `Installed`. The error carries the committed publication. |
| `Active` | `Superseded` | Another receipt of the same module becomes `Active` in the same generation. | Both changes commit or neither does. |
| `Superseded`, `Installed` | `Active` | Rollback. Approval, content verified again, admission equal to the stored manifest, current trust. | The former selection stays active. |
| `Installed`, `Active`, `Superseded` | `Removed` | Uninstall. Approval, and no retained receipt depends on it. | Unchanged, with `dependency_in_use` or `scope_changed`. |

An update is resolve, verify, install and activate of another version. It has no state of its own. A failed activation leaves the former version active.

Eligibility is a separate condition of an `Active` receipt: `Eligible` or `Ineligible(LifecycleCode)`. Revoked trust, damaged content or an unreadable authority makes a receipt ineligible and does not change its state.

**Publication.** Each scope has its own machine. [FR-063](../functional/modules/FR-063-recover-publication.md) owns its rules.

| State | Evidence | Next |
|---|---|---|
| `NeverEnrolled` | No enrollment, and no reference or an empty genesis reference | `Settled` on the first write |
| `Settled(generation)` | Enrollment and a valid reference, no intent | `Publishing` |
| `Publishing` | A durable intent exists | `Settled` after a durable reference and a retired intent |
| `Uncertain` | An intent exists and no writer holds the gate | `Settled` after `ix modules repair` |
| `Invalid` | Enrollment, reference or generation is missing or malformed | None. The operator restores the state. |

Readers refuse `Uncertain` and `Invalid`. Repair confirms the observed reference and never selects the other generation.

**Invocation.** A module command has the states `Admitted`, `Leased`, `Probing`, `Running`, `Cancelling` and `Finished`. The `ix-module` crate owns the wire phase in `ProtocolPhase`. The host owns only supervision around it. A lease keeps the artifact content until the child has started.

### Cluster lifecycle

`ix-cluster` owns this lifecycle. The subject is one `Target` on one Docker daemon. Docker, kind and the Kubernetes API are the authority. ix persists no cluster state.

```text
Absent -> Creating -> Ready <-> Degraded
             ^          |          |
             |          v          v
             |        Halting -> Halted -> Starting -> Ready
             |
Absent <- Deleting <- any observed state
```

| State | Evidence |
|---|---|
| `Absent` | kind answered and does not list the target. |
| `Creating` | This process runs `init` and holds the cluster lease. |
| `Ready` | Every member runs, the API is ready, every node is `Ready` and no pod is unhealthy. |
| `Degraded` | The cluster exists and at least one observed part is not ready. The reasons are listed. |
| `Halting` | This process stops member nodes under the lease. |
| `Halted` | Every member exists and none runs. |
| `Starting` | This process starts member nodes under the lease, or waits for the API. |
| `Deleting` | This process deletes the target under the lease. |
| `Unknown` | An observation failed, was denied or contradicts the bound identity. The code is kept. |

`Creating`, `Halting`, `Starting` and `Deleting` belong to the process that holds the lease. Another process reports the last observable state with the holder `Held`. It does not guess the operation. The holder is `Idle`, `Held` or `Unknown`.

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Absent`, `Degraded`, `Ready` | `Creating` | `init`. Preflight of tools, manifests, credentials and deadlines, then the lease. | The first failed stage ends the run. Later stages are `Skipped`. A new `init` observes and resumes. |
| `Creating` | `Ready` | All selected bootstrap phases completed. | `Degraded` when the cluster exists, otherwise `Absent`. Completed effects stay. |
| `Ready`, `Degraded` | `Halting` | `stop`. The member set is unchanged. | Each node reports its own outcome. A mixed result is `Degraded`. |
| `Halting` | `Halted` | Every member was observed stopped. | `Degraded` or `Unknown`. Run `stop` again. |
| `Halted`, `Degraded` | `Starting` | `start`. The member set is unchanged. | Each node reports its own outcome. |
| `Starting` | `Ready` | Members run and the API answers before its deadline. | `Degraded` with `api_not_ready`. A tunnel failure adds a warning and does not change the state. |
| any except `Absent` | `Deleting` | `down`. Two confirmations or `--yes`, the same members as displayed. | `Unknown` until observed again. |
| `Deleting` | `Absent` | kind no longer lists the target. | `Degraded` with `cluster_failed`. |

The bootstrap phases are the thirteen values of `Phase` in `ix-cluster`. Each has the result `Running`, `Completed`, `Failed`, `Skipped` or `Interrupted`.

### Release lifecycle

`ix-deploy` owns this lifecycle. The subject is one `ReleaseKey` on one verified `ClusterIdentity`. Helm revision records and workload status are the authority.

```text
Absent -> Creating -> Ready <-> Degraded
                        |  \       |
                        |   Updating
                        v
                     Halting -> Halted
```

| State | Evidence |
|---|---|
| `Absent` | A complete revision list has no revision of this release. |
| `Creating` | This process dispatched a Helm install. |
| `Updating` | This process dispatched a Helm upgrade or a workload repair. |
| `Ready` | The deployed revision records the intent, and all rendered workloads and credentials match. |
| `Degraded(reason)` | The release exists. The reason is `helm_failed`, `workload_failed`, `workload_pending` or `intent_differs`. |
| `Halting` | This process uninstalls the release. |
| `Halted` | No revision remains and claims of the release remain. |
| `Unknown(reason)` | The reason is `unreadable`, `foreign_owner`, `operation_pending` or `intent_unrecorded`. |

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Absent`, `Halted` | `Creating` | Apply. Valid whole plan, all credentials available, guard held, state observed again. | Settled by a new observation, never by the Helm exit alone. |
| `Ready`, `Degraded` | `Updating` | Apply with another intent, a changed image or a pending workload. | As above. A verified workload restart is not repeated. |
| `Creating`, `Updating` | `Ready` | The new revision records the intent and all workloads are ready. | `Degraded`, or `Unknown` after an interruption. Apply again. |
| `Ready`, `Degraded` | `Halting` | Halt. The recorded chart and owner match the selection. | The row is `Failed` with a code. Other rows continue. |
| `Halting` | `Halted`, `Absent` | Revisions and owned objects are observed gone. `Absent` when no claim remains. | `Degraded` or `Unknown`. Halt again. |
| `Unknown(operation_pending)` | `Degraded(helm_failed)` | An explicit operator recovery. No Helm process of ix holds the guard, and the pending revision is unchanged between two reads. | Unchanged. |

`Unknown` permits no effect. `Change::Indeterminate` keeps this rule for the plan.

A deployment operation also reports one `Outcome` for each release. An outcome describes the attempt, and a state describes the release. `Blocked` and `Unstarted` are outcomes and never states.

### Identity bootstrap lifecycle

`ix-identity`, a new library crate, owns this lifecycle. The subject is the administrator of the identity release on one cluster. The identity service is the authority for the account. Kubernetes is the authority for the published Secret.

```text
Unavailable -> Unseeded -> Seeding -> Published -> Operational
                              |            ^
                              v            |
                          Unresolved -> Recovering
```

| State | Evidence |
|---|---|
| `Unavailable` | The identity release is not `Ready`, or its profile is not admitted. |
| `Unseeded` | The identity service answered that no administrator exists. |
| `Seeding` | This process ran the one irreversible seed command and has no confirmed publication. |
| `Published(generation)` | The credential Secret of this generation was confirmed. |
| `Operational(generation)` | The administrator changed the bootstrap credential. The Secret has no use. |
| `Unresolved` | An administrator exists and no evidence binds it to a published generation. |
| `Recovering` | This process ran the explicit recovery command. |

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Unavailable` | `Unseeded` | The release is ready and the elevated principal passed preflight. | Unchanged, with the refusal code. |
| `Unseeded` | `Seeding` | Explicit identity bootstrap, cluster lease held, all rights checked before the seed command. | A refused command stays `Unseeded`. A lost reply is `Unresolved`. |
| `Seeding` | `Published` | The Secret write was confirmed. | `Unresolved`. The credential is not shown and not retried. |
| `Published` | `Operational` | The provider reports the generation as consumed. | Unchanged. |
| `Unresolved`, `Published`, `Operational` | `Recovering` | `reset-admin`, elevated context, cluster lease. | `Unresolved` when the reply or the publication is lost. |
| `Recovering` | `Published` | The new Secret was confirmed. | `Unresolved`. |

A repeated `init` in `Published` or `Operational` succeeds without a change. In `Unresolved` it refuses and names recovery. ix never seeds twice to find out the state.

**Settings change.** A mutation has the stages `Read`, `SecretWritten`, `ConfigWritten`, `RollingOut` and `Settled`. Each write is bound to the resource version that was read. A lost reply is `Unresolved` and names the stage.

**Account operations.** They are single exchanges with a scoped grant. Invitation has the observed states `Absent`, `Pending` and `Claimed`. A lost reply of a write is `Unresolved`. ADR-003 owns their authority.
