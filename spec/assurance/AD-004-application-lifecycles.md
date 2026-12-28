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

The target is stated in the present tense. [The gap list](#gap-list) states where the code at `d417639` differs. Existing functional requirements keep their authority. FR-062, FR-065, FR-071, FR-141, FR-142 and FR-163 are amended in this change to agree with it. A new or changed rule has its own requirement, listed under [requirements](#requirements).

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

**Publication.** Each scope has its own machine. [FR-063](../functional/modules/FR-063-recover-module-publication.md) owns its rules.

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
Absent <- Deleting <- any state with proven members

Unknown(api_unreadable) -> Creating, Halting, Starting or Deleting
Unknown -> the state that the next complete observation proves
```

| State | Evidence |
|---|---|
| `Absent` | kind answered and does not list the target. |
| `Creating` | This process runs `init` and holds the cluster lease. |
| `Ready` | Every member runs, the API is ready, every node is `Ready` and no pod is unhealthy. |
| `Degraded` | The cluster exists and at least one observed part is not ready. The reasons are listed. An API that misses the bounded wait of `init` or `start` gives `api_not_ready`. |
| `Halting` | This process stops member nodes under the lease. |
| `Halted` | Every member exists and none runs. |
| `Starting` | This process starts member nodes under the lease, or waits for the API. |
| `Deleting` | This process deletes the target under the lease. |
| `Unknown(reason)` | `membership_unreadable`: the daemon, kind or member evidence failed or contradicts the bound identity. `api_unreadable`: the members are proven, and a Kubernetes read failed or was denied. The code is kept. |

`Creating`, `Halting`, `Starting` and `Deleting` belong to the process that holds the lease. Another process reports the last observable state with the holder `Held`. It does not guess the operation. The holder is `Idle`, `Held` or `Unknown`.

Every status command has one exit rule. It exits 1 only when a read failed. `Absent`, `Halted` and `Degraded` are complete answers and exit 0. The rule covers the whole document: a `Ready` cluster with an unreadable app part exits 1.

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Absent`, `Halted`, `Degraded`, `Ready`, `Unknown(api_unreadable)` | `Creating` | `init`. It resumes stopped members in place and never recreates an existing cluster. Preflight of tools, manifests, credentials and deadlines, then the lease. | The first failed stage ends the run. Later stages are `Skipped`. A new `init` observes and resumes. |
| `Creating` | `Ready` | All selected bootstrap phases completed. | `Degraded` when the cluster exists, `Absent` when kind answers that it does not, and `Unknown` when the evidence cannot be read. Completed effects stay. |
| `Ready`, `Degraded`, `Halted`, `Unknown(api_unreadable)` | `Halting` | `stop`. The member set is unchanged. A stopped member gets no effect, so a repeated `stop` of a `Halted` cluster changes nothing. | Each node reports its own outcome. A mixed result is `Degraded`. |
| `Halting` | `Halted` | Every member was observed stopped. | `Degraded` or `Unknown`. Run `stop` again. |
| `Halted`, `Degraded`, `Ready`, `Unknown(api_unreadable)` | `Starting` | `start`. The member set is unchanged. A running member gets no effect, so a repeated `start` of a `Ready` cluster only waits for the API. | Each node reports its own outcome. |
| `Starting` | `Ready` | Members run and the API answers before its deadline. | `Degraded` with `api_not_ready`, or `Unknown` when the evidence cannot be read. A tunnel failure adds a warning and does not change the state. |
| `Ready`, `Degraded`, `Halted`, `Unknown(api_unreadable)` | `Deleting` | `down`. Two confirmations or `--yes`, the same members as displayed. | `Unknown` until observed again. |
| `Deleting` | `Absent` | kind no longer lists the target. | `Degraded` with `cluster_failed`, or `Unknown` when the evidence cannot be read. |
| `Unknown(reason)` | the proven state | The next invocation observes the cluster again. No effect is needed. | `Unknown`. |

`Unknown(membership_unreadable)` refuses `init`, `start`, `stop` and `down`. `Unknown(api_unreadable)` refuses every operation that needs the Kubernetes API. `init`, `start`, `stop` and `down` rest on proven members, so they stay available and can repair the cluster.

The FSL model in `crates/ix-cluster/verification/` states these rows. It proves that every state can be reached, that a path to `Ready` and to `Absent` remains from each of them, and which state can start each command. A change of a row changes the model too.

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
| `Ready` | All workloads of the deployed release are ready. When the operation selected an intent, the revision records that intent and the credentials match. The observation before the first credential lookup compares no credential. |
| `Degraded(reason)` | The release exists. The reason is `helm_failed`, `workload_failed`, `workload_pending`, `scaled_to_zero` or `intent_differs`. A deployed revision of the selected chart without a recorded intent has `intent_differs`, and so has a release whose managed credentials differ. [FR-210](../functional/local/FR-210-report-release-state.md) gives the order of the reasons. |
| `Halting` | This process uninstalls the release. |
| `Halted` | This process removed the release and observed that no revision remains. A later read reports `Absent`, because claims name no release. |
| `Unknown(reason)` | The reason is `unreadable`, `foreign_owner` or `operation_pending`. |

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Absent`, `Halted` | `Creating` | Apply. Valid whole plan, all credentials available, guard held, state observed again. | Settled by a new observation, never by the Helm exit alone. |
| `Ready`, `Degraded` | `Updating` | Apply with another or an unrecorded intent, a changed image or a pending workload. An unrecorded intent is upgraded once, as [FR-110](../functional/local/FR-110-reconcile-deployment-retries.md) requires. | As above. A verified workload restart is not repeated. |
| `Creating`, `Updating` | `Ready` | The new revision records the intent and all workloads are ready. | `Degraded`, or `Unknown` after an interruption. Apply again. |
| `Ready`, `Degraded` | `Halting` | Halt. The recorded chart and owner match the selection. | The row is `Failed` with a code. Other rows continue. |
| `Halting` | `Halted` | No revision remains and owned objects are gone. | `Degraded` or `Unknown`. Halt again. |
| `Unknown(operation_pending)` | `Halting` | An explicit halt of the release that an interrupted Helm command left behind. | Unchanged, with a code. |

A status read selects no intent and reads no Secret. It classifies from workloads only and never reports `intent_differs`, `helm_failed` or `operation_pending`.

`Unknown` permits no apply. `Change::Indeterminate` keeps this rule for the plan. Only the halt of a pending revision leaves `Unknown` through an effect.

A deployment operation also reports one `Outcome` for each release. An outcome describes the attempt, and a state describes the release. `Blocked` and `Unstarted` are outcomes and never states.

### Identity bootstrap lifecycle

`ix-identity`, a new library crate, owns this lifecycle. The subject is the administrator of the identity release on one cluster. The identity service is the authority for the account. Kubernetes is the authority for the published Secret.

```text
Unavailable -> Unproven -> Seeding -> Published -> Operational
                              |  ^        ^
                              v  |        |
                      Unresolved -> Recovering
```

| State | Evidence |
|---|---|
| `Unavailable` | The identity release is not `Ready`, or its profile is not admitted. |
| `Unproven` | The release is ready, and this process has no answer about an administrator. |
| `Seeding` | This process sent the seed command and has no confirmed publication. |
| `Published(generation)` | The credential Secret of this generation was confirmed. |
| `Operational(generation)` | The administrator changed the bootstrap credential. The Secret has no use. |
| `Unresolved` | An administrator exists or may exist, and no evidence binds it to a published generation. |
| `Recovering` | This process sent the explicit recovery command. |

The seed command is conditional. It creates an administrator only when none exists, and otherwise answers `admin_exists` without a change. Its reply is therefore the first evidence, and no separate query for absence is needed.

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Unavailable` | `Unproven` | The release is ready and the elevated principal passed preflight. | Unchanged, with the refusal code. |
| `Unproven` | `Seeding` | Explicit identity bootstrap, cluster lease held, all rights checked before the seed command. | A command that was refused before execution stays `Unproven`. A lost reply is `Unresolved`. |
| `Seeding` | `Published` | The command returned a credential, and the Secret write was confirmed. | `Unresolved`. The credential is not shown. |
| `Seeding` | `Published`, `Operational` | The command answered `admin_exists`, and the provider binds the administrator to a generation. | `Unresolved` with `generation_unreported`. |
| `Published` | `Operational` | The provider reports the generation as consumed. | Unchanged. |
| `Unproven`, `Unresolved`, `Published`, `Operational` | `Recovering` | `reset-admin`, elevated context, cluster lease. | `Unresolved` when the reply is lost. A missing or non-administrator named target changes nothing. |
| `Recovering` | `Published` | The command returned a credential, and the new Secret was confirmed. | `Unresolved`. |
| `Recovering` | `Seeding` | The recovery named no user and the definitive answer is that no administrator exists. The seed command is sent once. | `admin_exists` after this answer is a conflict and gives `Unresolved`. |

One invocation sends the seed command at most once. A repeated `init` in `Published` or `Operational` succeeds without a change. In `Unresolved` it names recovery.

**Settings change.** A mutation has the stages `Admitted`, `SecretWritten`, `ConfigWritten`, `RollingOut` and `Settled`. Each write is bound to the resource version that was read. A lost reply is `Unresolved` and names the stage.

**Account operations.** They are single exchanges with a scoped grant. Invitation has the observed states `Absent`, `Pending` and `Claimed`. A lost reply of a write is `Unresolved`. ADR-003 owns their authority.

### Tunnel lifecycles

`ix-tunnel` owns two lifecycles. The connector is one cloudflared release on one cluster. An exposure is the intent for one application release.

| Connector state | Evidence |
|---|---|
| `Absent` | Neither the release nor its credential Secret exists. |
| `Applying(stage)` | This process admits the chart, writes the Secret or applies the release. |
| `Ready` | The deployed revision matches and the workload is ready. |
| `Degraded(reason)` | The release exists and its workload progresses or failed. |
| `CleanupPending(reason)` | The release is gone and its Secret remains. The reason is `unfenced`, `in_use` or `changed`. |
| `Unknown(reason)` | The chart, workload or Secret cannot be observed. |

`up` moves `Absent`, `Degraded` or `CleanupPending` to `Applying`, then to `Ready`. `down` moves every state to `Absent` or `CleanupPending`. `CleanupPending` is persisted, because no cluster object proves who owns the Secret. A failed stage reports its name and leaves an observable state.

| Exposure state | Evidence |
|---|---|
| `Unexposed` | No record exists for the release. |
| `Applying(prior, proposed)` | The record was written before the Helm change. |
| `Active(intent)` | The release values and the served hosts match the intent. |
| `Drifted(intent)` | The record is `Active` and the observed values or hosts differ. This state is derived. |
| `Removing(projection)` | The record was written before the withdrawal. |
| `Unknown(reason)` | The record is unreadable, or the release cannot be observed. |

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Unexposed`, `Active`, `Drifted` | `Applying` | `expose`. Route admitted before and after the plan, release guard held. | The record stays. No automatic rollback. |
| `Applying` | `Active` | The observed values equal the proposed projection. | A prior match can be applied again. A mixed match stays pending and names `helm rollback`. |
| any recorded state | `Removing` | `unexpose`. | The record stays. |
| `Removing` | `Unexposed` | The hosts are observed withdrawn. | `up` or `unexpose` continues the removal. `expose` refuses. |

A connector that is `Ready` with an exposure that is `Drifted`, pending or `Unknown` is not a successful tunnel status.

### Secret store lifecycle

`ix-secrets` owns this lifecycle. Its subjects are the backend selection of a session and one age store.

| Backend state | Evidence |
|---|---|
| `Keyring` | The operator selected it, or the automatic probe succeeded. |
| `AgeSelected` | The operator selected the age file. |
| `AgeFallback(reason)` | Automatic selection found no usable keyring. The reason is `absent`, `locked` or `failed`. |
| `Unavailable(reason)` | The selected backend cannot be used. |

A session selects its backend once. A fallback reads the age store and keeps its reason. Before a takeover, writes to shared age storage stay refused under every selection.

The takeover record of a user config root selects its intended shared age writer.

| Shared writer | Evidence | Transitions |
|---|---|---|
| `Npm` | The record is absent, malformed, or fails the protected file read. | `ix config takeover` to `Rust`, unless the store cannot be read or a TypeScript `ix` is detected. |
| `Rust` | The record is valid and passes the protected file read. | A successful `ix config takeover --undo` removes the record and returns to `Npm`. |

Rust can write only in `Rust` and only when the write detects no TypeScript `ix` on the invoking process's absolute `PATH`. A detected TypeScript `ix` blocks that write and leaves the record in place. In either state Rust can read a store that meets [FR-080](../functional/secrets/FR-080-shared-age-store.md). [FR-204](../functional/host/FR-204-take-over-shared-state.md) owns the write authority and the comparison made against the unlocked npm writer.

| Age store state | Evidence |
|---|---|
| `Absent` | No published directory exists. |
| `Staged` | A complete store waits in the stage directory under the writer lock. |
| `Published` | The identity and blobs are published and valid. |
| `Replacing` | A pending blob exists under the writer lock. |
| `CommitUnconfirmed` | Publication or removal succeeded, and the directory sync failed. The change may already be visible and durability is unknown. |
| `Invalid(reason)` | A file is an alias, has unsafe permissions or cannot be decrypted. |

The transitions are `Absent` to `Staged` to `Published`, and `Published` to `Replacing` to `Published`. Cancellation is honored until publication. An abandoned stage or pending file grants nothing, and the next writer removes it. `CommitUnconfirmed` recovers through a read and a repeated sync. ix never replaces an `Invalid` store.

Import has no state of its own. It refuses an occupied destination and compares the source again before it reports success.

### Self-update lifecycle

The `ix` binary owns this lifecycle, because its subject is the running executable. `ix-cli-kit` owns the call to the package manager.

```text
Idle -> Checked -> BackedUp -> Installing -> Verifying -> Updated
                                   |             |
                                   +-------------+--> Restoring -> RolledBack
                                                          |
                                                          v
                                                    RestoreFailed

Interrupted -> Updated, RolledBack or RestoreFailed
```

| From | To | Trigger and guard | Failure and recovery |
|---|---|---|---|
| `Idle` | `Checked` | The owner is confirmed and the source head was read. | `Unknown` head, with a reason. An explicit update can proceed and states this. |
| `Checked` | `BackedUp` | Explicit command, or opt-in with a live head. A private copy and its journal are durable. | `Idle`. The binary is unchanged. |
| `BackedUp` | `Installing` | Signals deferred, manager started. | `Idle` with `update_failed`. The journal and copy are removed. |
| `Installing` | `Verifying` | The manager succeeded. | `Idle` with `update_failed` when the binary is byte-identical. `Restoring` when it changed. |
| `Verifying` | `Updated` | Receipt, probe and revision agree. The journal and copy are removed. | `Restoring`. |
| `Restoring` | `RolledBack` | The copy replaced the executable. The journal is removed. | `RestoreFailed`. The journal and copy stay, and the path is shown. |
| `Interrupted` | `Updated` | `ix update`. The present executable passes verification, or only the cleanup remained. | `Restoring`. |
| `Interrupted` | `RolledBack` | The present executable is the former one, or the copy replaced it. | `RestoreFailed`. |
| `RestoreFailed` | `Interrupted` | The updating process ended. | None. |

The journal names the phase, executable, copy and former revision. A journal whose lock is free is an `Interrupted` update in every phase. `ix doctor` reports it. `ix update` resolves it before it proves the owner, because a rejected replacement can make the owner unconfirmed. An executable that cannot start cannot resolve it. The operator then moves the copy back, as [FR-141](../functional/host/FR-141-restore-previous-binary.md) states.

The owner is `Cargo`, `Npm`, `Pinned` or `Unconfirmed(reason)`. Only `Cargo` and `Npm` can leave `Checked`.

### Telemetry consent

Consent is `Disabled`, `Enabled` or `Unknown(reason)`. `Unknown` acts as `Disabled`, and `ix doctor` shows its reason. An observation goes from `Measured` to `Admitted` to `Delivered` or `Dropped`. Consent is read again before `Admitted`. Nothing is replayed.

### Typed events

An operation writes its events to one `EventSink`. The event is a closed enum of the domain crate. Each lifecycle event carries a `Transition` with the subject, the former state and the new state.

| Event | Owner | Variants |
|---|---|---|
| `ModuleLifecycleEvent` | `ix-marketplace` | `Module(Transition)`, `Scope(Transition)`, `Download`, `Finished(Publication)` |
| `ModuleEvent` | `ix-marketplace` | `Progress`, `Diagnostic`, `Stderr` from an untrusted child, `Finished` |
| `ClusterEvent` | `ix-cluster` | `State(Transition)`, `Phase(InitProgress)`, `Member(MemberReport)`, `Warning(ErrorCode)`, `Finished` |
| `DeployEvent` | `ix-deploy` | `State(Transition)`, `Phase`, `Workload`, `Node`, `Kept`, `Warning(DeployErrorCode)`, `Finished` |
| `IdentityEvent` | `ix-identity` | `Bootstrap(Transition)`, `Settings(stage)`, `Exchange(effect, outcome)`, `Finished` |
| `TunnelEvent` | `ix-tunnel` | `Connector(Transition)`, `Exposure(Transition)`, `Warning(ErrorCode)`, `Finished` |
| `SecretEvent` | `ix-secrets` | `Backend(state)`, `Store(Transition)`, `Entry(address, change)`, `Finished` |
| `UpdateEvent` | `ix` | `Phase(Transition)`, `Owner`, `Finished` |
| `AppEvent` | `ix` | One variant for each event type above |

`AppEvent` is the only input of the console, the JSON encoder and the telemetry projection. It has no public encoding, and no command prints the event stream. `Finished` carries the shared report type. `--json` prints that report without an envelope. A status read changes no state and emits only `Finished`. `OperationEvent` in `ix-telemetry` stays the allowlisted projection of `Finished` under [FR-088](../functional/host/FR-088-allowlisted-operation-events.md).

Rules for every event:

- It is emitted after the evidence for the new state.
- It never carries a credential, raw provider output or an unchecked path. A generated password reaches the operator through the explicit secret channel only.
- Its strings from a child or a provider are marked untrusted and are bounded.
- Its order is the order of the changes of one subject.

### Shared contract types

| Boundary | Type | Owner | Readers |
|---|---|---|---|
| Module manifest and protocol | `ModuleManifest`, `ModuleFrame`, `TerminalReport` | `ix-module` (external) | marketplace, authoring, deploy, elements, telemetry, auth |
| Module receipt | `Receipt`, `Activation` (private), `ModuleListing`, `Publication` | `ix-marketplace` | host, deploy |
| Catalog | `CatalogIndex`, `CatalogRelease`, `ResolutionLock` | `ix-marketplace` | host, authoring, discovery |
| Server chart definition | `DeploymentDefinition` | `ix-marketplace` | deploy |
| Deployable | `Chart`, `DeployableRole` | `ix-discovery` | deploy, tunnel, host |
| Cluster identity and context | `ClusterIdentity`, `Context`, `DeploymentGuard` | `ix-cluster` | deploy, tunnel, identity |
| Local status JSON | `LocalReport`, which embeds `ClusterStatus` and one `ReleaseState` for each app | `ix-cluster` | host text, `--json` of `status` and `list` |
| Module status operation | version 1 result of [FR-163](../functional/local/FR-163-provide-local-operations.md), projected from `ClusterStatus` | `ix` | granted modules |
| Release state | `ReleaseState` and its reasons | declared in `ix-cluster`, classified from revisions in `ix-deploy` | status, apply, halt, progress |
| Release identity | `ReleaseKey` | `ix-deploy` | tunnel, host |
| Release operation JSON | `ApplyReport`, `HaltReport` | `ix-deploy` | host text, `--json`, module operations |
| Tunnel status JSON | `TunnelStatus` | `ix-tunnel` | host |
| Operator identity API | `ix-operator/1` request and reply types | `ix-identity` | host, fixtures of the provider repositories |
| Module operation requests | `OperationName` and the request and result types | `ix-module` for the envelope, the domain crate for the body | module authors |
| Transition, sink, clock | `Transition`, `EventSink`, `Clock` | `ix-lifecycle` | every domain crate |

Each JSON contract that leaves the process has a `schema_version` member and rejects unknown members on read. A decoder of a foreign system, such as Docker, Kubernetes, Helm or Cargo, ignores extra members. It refuses a missing or unknown value in a member that it uses.

### Effect traits

| Effect | Trait | Owner |
|---|---|---|
| Docker, kind, kubectl and Helm processes, cancellation, wait | `Executor` | `ix-cluster` |
| Kubernetes API | `KubernetesApi`, `ConditionalApi` | `ix-cluster`, `ix-deploy` |
| Release application | `ApplySession`, `WorkloadRuntime`, `LocalImageRuntime` | `ix-deploy` |
| Chart registry | `ChartSource`, `PublicChartSource` | `ix-discovery` |
| Module catalog and package registry | `CatalogFetcher`, `PackageFetcher`, `ArtifactProvider` | `ix-marketplace` |
| Module authority and trust | `Authority`, `Admission` | `ix-marketplace` |
| Fault injection and cancellation of publication | `LifecycleControl` | `ix-marketplace` |
| Operating system keyring | `Keyring` | `ix-secrets` |
| Credential lookup | `CredentialSource`, `RegistryCredentialLookup`, `CatalogCredentialLookup`, `CredentialBroker` | the consuming crate |
| Age store files | `AgeFiles` | `ix-secrets` |
| Tunnel records and authority | `ExposureRecords`, `Authority` | `ix-tunnel` |
| Identity provider | `Transport`, `Principals` | `ix-identity` |
| Package manager, probe, source head | `UpdateManager` | `ix` |
| Monotonic and wall clock | `Clock` | `ix-lifecycle` |
| Telemetry delivery | `Exporter` | `ix-telemetry` |

A lifecycle takes its effects as arguments. Only `main` and the host composition create the real implementations.

### Error codes

| Crate | Code enum | Prefix of new codes |
|---|---|---|
| `ix-marketplace` | `LifecycleCode` with `LifecycleCause`, `CatalogErrorCode`, `ExecutionErrorCode` | none |
| `ix-cluster` | `ErrorCode` | `cluster_` |
| `ix-deploy` | `DeployErrorCode` | `deploy_` |
| `ix-identity` | `IdentityErrorCode` | `identity_` |
| `ix-tunnel` | `ErrorCode` | `tunnel_` |
| `ix-secrets` | `SecretsErrorCode` | none |
| `ix` update | `UpdateErrorCode` | `update_` |
| `ix-telemetry` | `ExportError` | `telemetry_` |

Published spellings do not change. Each enum is `Copy`, has `as_str`, and is matched exhaustively by one outcome function in the host. State reasons, such as `workload_failed`, are also closed enums with `as_str`. They are not error codes.

Every code has one of four meanings for the operator: correct the request, satisfy a prerequisite, observe again, or run an explicit recovery. The codes for an uncertain effect are `publication_uncertain`, `retirement_unconfirmed`, `deploy_indeterminate` and `identity_unresolved`. None of them permits an automatic retry of a write.

## Decisions

[ADR-004](../architecture/ADR-004-explicit-lifecycles.md) owns the general rules. These choices apply them:

- The cluster and release states extend the planned set with `Starting`, `Updating`, `Deleting` and `Unknown`. The code already has those operations and evidence.
- `Halted` means stopped nodes for a cluster. For a release it means that a halt removed the release.
- A lease holder never writes its operation to disk for other processes. They report `Held`, because a written name can outlive its process.
- `Superseded` is persisted. The active set alone cannot tell a former selection from a receipt that was never active.
- `CleanupPending`, exposure intent and the update journal are persisted for the same reason.
- Rollback accepts an `Installed` receipt as well as a `Superseded` one, as [FR-062](../functional/modules/FR-062-publish-module-activations.md) allows.

### Requirements

| Requirement | Subject |
|---|---|
| [FR-207](../functional/host/FR-207-emit-lifecycle-events.md) | Typed events and their consumers |
| [FR-208](../functional/modules/FR-208-report-module-state.md) | Module state in listings |
| [FR-209](../functional/local/FR-209-report-cluster-state.md) | Cluster state and status JSON |
| [FR-210](../functional/local/FR-210-report-release-state.md) | Release state with its reason |
| [FR-211](../functional/local/FR-211-resolve-identity-bootstrap-state.md) | Identity bootstrap state |
| [FR-212](../functional/local/FR-212-report-unproven-exposures.md) | Tunnel exposures without evidence |
| [FR-213](../functional/host/FR-213-recover-interrupted-update.md) | Interrupted self-update |

## Risks

| Risk | Owner and checkpoint |
|---|---|
| Status becomes degraded for clusters that passed before. The exit code stays 0. | The cluster owner changes FR-071 output, its golden files and the documentation in one pull request. |
| The new receipt format is unreadable for an older binary. | The marketplace owner tests both directions. The older binary refuses with `state_invalid` and writes nothing. |
| The identity provider cannot report a credential generation. | The identity provider owner adds it to `ix-operator/1`. Until then a repeated bootstrap stays `Unresolved`. |
| A later need for a JSON event stream. | The host owner adds a requirement and a published schema before a command prints events. |
| Moving identity to a crate conflicts with open identity work. | The code lead moves files in a commit without behavior changes, after the open identity branches merge. |
| Two cluster operations run on hosts that share one remote daemon. | The lease is local to a user. The cluster owner keeps the supported scope at one local daemon. |

## Gap list

The order is the order of work. Paths are relative to `crates/`. Line numbers refer to `d417639`. A gap with *defect* can give the operator a wrong answer today.

| ID | Gap | Files | Target |
|---|---|---|---|
| G-01 | *Defect.* Cluster status hides a `Running` pod that is not ready, such as one that crash-loops. It then prints "All pods healthy." FR-071 kept this filter from npm, so this is also a rule change. | `ix-cluster/src/health.rs:109`, `ix/src/cluster.rs:368`, `ix/src/deployment/operations.rs:281` | FR-209 |
| G-02 | *Defect.* Tunnel status shows only recorded hosts that are served. An `Active` exposure that is not served has no row, and the summary is successful. The summary is also successful while an exposure is pending. | `ix-tunnel/src/status.rs:135`, `ix/src/tunnel.rs:581` | FR-212 |
| G-03 | *Defect.* A hard kill during self-update leaves a new, unverified binary and an orphan copy. Nothing reports them. | `ix/src/update/install.rs:163`, `ix/src/doctor.rs` | FR-213 |
| G-04 | Preflight explains an unfinished revision and names the halt. The later observation of the same release drops that reason, because `ReleaseObservation::Unknown` has none. | `ix-deploy/src/live.rs:566`, `ix-deploy/src/plan.rs:274`, `ix-deploy/src/plan.rs:705` | FR-210 |
| G-05 | An explicit offline check shows an unreadable update cache as no cached check, and a clock before the epoch becomes zero. FR-142 allowed the first, so this is a rule change. | `ix/src/update/check.rs:36`, `ix/src/update/check.rs:83`, `ix/src/update.rs:127` | FR-213 |
| G-06 | No shared `Transition`, `EventSink` or `Clock` exists. | new `ix-lifecycle/`, `Cargo.toml` | FR-207 |
| G-07 | A module receipt is only present and optionally active. `Installed` and `Superseded` look the same. `ModuleListing` has an optional activation in place of a state. | `ix-marketplace/src/lifecycle/model.rs:416`, `ix-marketplace/src/lifecycle/model.rs:504`, `ix-marketplace/src/lifecycle/store.rs:49`, `ix/src/lifecycle.rs:462` | FR-208 |
| G-08 | Module publication emits no event. `FailurePoint` names the boundaries, and only fault injection reads them. | `ix-marketplace/src/lifecycle/engine.rs:416`, `ix-marketplace/src/lifecycle/model.rs:456` | FR-207 |
| G-09 | No cluster state type exists. State is a `running` boolean per member, an optional `api_ready` boolean and an error. A halted cluster ends status in an error. | `ix-cluster/src/cluster.rs:250`, `ix-cluster/src/cluster.rs:339`, `ix-cluster/src/health.rs:16` | FR-209 |
| G-10 | Cluster power and teardown emit no event. Bootstrap uses a closure over `InitProgress`. | `ix-cluster/src/cluster.rs:856`, `ix-cluster/src/cluster.rs:1011`, `ix-cluster/src/bootstrap.rs:391` | FR-207 |
| G-11 | Cluster and tunnel status have no JSON output. Module operations define their own `Node`, `Pod`, `Release` and `Deployable` copies. | `ix/src/cluster.rs:321`, `ix/src/deployment/operations.rs:275`, `ix/src/tunnel.rs:535`, `ix/src/routes.rs` | `LocalReport`, `TunnelStatus`, one version 1 projection |
| G-12 | No release state type joins the observation, revision and workload enums. The console derives a row state from workloads itself. | `ix-deploy/src/plan.rs:274`, `ix-deploy/src/revision.rs:29`, `ix-deploy/src/live.rs:67`, `ix/src/deployment/progress.rs:69` | FR-210 |
| G-13 | Reports carry conditions as text: a tunnel warning, a halt cleanup failure, a halt message, a pod phase and an age. | `ix-cluster/src/cluster.rs:345`, `ix-deploy/src/live/halt.rs:54`, `ix-cluster/src/health.rs:24` | typed codes and values |
| G-14 | Identity logic, its code enum and its provider traits are private to the binary. | `ix/src/identity.rs`, `ix/src/identity/` | new `ix-identity/` |
| G-15 | Bootstrap evidence has types and no source. The observer always answers that nothing is known, so a repeated bootstrap is always `Unresolved`. | `ix/src/identity/admin.rs:507`, `ix/src/identity/admin.rs:570` | FR-211 |
| G-16 | The stages of a settings change exist as messages and in a test enum. | `ix/src/identity/settings.rs:865`, `ix/src/identity/settings.rs:1126` | `IdentityEvent::Settings` |
| G-17 | Two `ReleaseKey` types exist. One includes the cluster identity. | `ix-tunnel/src/release.rs:17`, `ix-deploy/src/plan.rs:60` | the tunnel record holds `ClusterIdentity` and the deploy key |
| G-18 | The connector stage is private and becomes text. `Workload` repeats `Rollout`. Tunnel operations emit no event. | `ix-tunnel/src/connector.rs:104`, `ix-tunnel/src/connector.rs:284`, `ix-tunnel/src/status.rs:19`, `ix-tunnel/src/controller.rs` | `TunnelEvent` |
| G-19 | Automatic start turns each tunnel error into two cluster codes and text. | `ix/src/tunnel.rs:671`, `ix-cluster/src/cluster.rs:231` | the hook returns a typed warning |
| G-20 | The host spells the cluster codes. Module and update failures reach the host as strings. `ExportError` has no `as_str`. | `ix/src/diagnostics.rs:44`, `ix/src/diagnostics.rs:329`, `ix/src/modules.rs:85`, `ix/src/update/install.rs:77`, `ix-telemetry/src/lib.rs:223` | one code enum per crate |
| G-21 | Helm status is compared as text in two crates. | `ix-deploy/src/helm.rs:290`, `ix-tunnel/src/controller.rs:593`, `ix-tunnel/src/connector.rs:736`, `ix-tunnel/src/provider.rs:149` | one `RevisionState` decoder in `ix-deploy` |
| G-22 | Undecodable release values and Ingress evidence become absent. | `ix-tunnel/src/provider.rs:225`, `ix-tunnel/src/provider.rs:261` | `Unknown(reason)` |
| G-23 | The age store phase is implied by files, and its file effects have no trait. The commands pass a cancellation check that never fires. | `ix-secrets/src/age_store/platform.rs:334`, `ix/src/secrets.rs:373`, `ix/src/secrets.rs:387`, `ix/src/secrets.rs:433` | `SecretEvent`, `AgeFiles` |
| G-24 | Lifecycle code reads the clock directly. `ix-auth` has a private `Clock`. | `ix-cluster/src/health.rs:68`, `ix/src/lifecycle.rs:275`, `ix/src/update/check.rs:34`, `ix/src/identity/admin.rs:85`, `ix/src/marketplace.rs:215`, `ix-auth/src/transport.rs:97` | `Clock` |
| G-25 | Self-update has no phase type, no event and no trait for its manager, probe and head read. | `ix/src/update.rs`, `ix/src/update/install.rs` | `UpdateEvent`, `UpdateManager` |
| G-26 | Unreadable telemetry consent becomes `Disabled` without a report. | `ix/src/telemetry.rs:251`, `ix/src/telemetry/local.rs:61` | `Unknown(reason)` in `ix doctor` |

G-01 to G-05 need no shared crate and can land first. G-06 comes before every gap that names an event. G-14 comes before G-15 and G-16. G-15 also needs the provider half of ADR-003.
