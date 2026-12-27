---
id: FR-065
title: "Bind local cluster operations to one verified target"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/stakeholder/StR-003"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: requires
---

## Description

The local controller SHALL bind each cluster lifecycle invocation to one kind provider and cluster name before dispatching provider effects.

## Inputs

| Domain | Source and boundary |
|---|---|
| `ClusterName` | Exact name from `IX_KIND_CLUSTER_NAME`, default `platform`. Admission uses the provider's name grammar and rejects empty, option-like and malformed values. |
| `ClusterTarget` | Bound Docker/kind provider identity, validated name and canonical `kind-<name>` context key. A request's config root selects its settings, credential references and deployment profile. It does not identify a separate container cluster. |
| `ClusterInstance` | Evidence from kind and its bound Docker provider identifying the currently observed cluster and member container identities. An empty successful inventory represents absence. A provider, permission, transport or decode error represents unavailable evidence. |
| `KubeContext` | Explicit client configuration and context bound to the target's API endpoint and trust identity. An operator context with a different name can be used when its endpoint and trust identify the same target. |
| `NodeId`, `ReleaseKey`, `ResourceKey` | Provider container identity, or cluster-scoped Helm release or Kubernetes resource identity. Namespaced keys include the namespace. Name prefixes and display labels do not establish ownership. |

## Outputs

`ClusterObservation` comes from live provider responses. It records the target, observed member set, per-node power observations and API reachability. The lifecycle derives its state as follows.

| State | Evidence |
|---|---|
| `Absent` | A successful kind inventory excludes the exact cluster name. |
| `Creating` | The current operation runs `init` for that target. |
| `Starting` | The current operation starts members, or its bounded readiness wait is in progress. |
| `Ready` | All observed members run, the selected API is ready, every node is ready and no pod is unhealthy. |
| `Halting` | The current operation stops members. |
| `Halted` | The provider lists members and all are stopped. |
| `Deleting` | The current operation deletes that target. |
| `Degraded` | Known members have mixed or failed power observations, the bounded API wait failed, a node or pod is not ready, or this invocation observed an unsatisfied bootstrap prerequisite after the target was created or resumed. |
| `Unknown` | An observation is unavailable. The state keeps its typed error. |

[AD-004](../../assurance/AD-004-application-lifecycles.md) owns the transitions, and [FR-209](./FR-209-report-cluster-state.md) owns the report. An unavailable observation never establishes another state. The report keeps unhealthy workloads as reasons apart from node power. Per-effect outcomes distinguish applied, already satisfied, failed, skipped and unknown completion. A canceled invocation may include both completed and unknown effects.

## Behavior

When resolving a target, the controller SHALL use one invocation settings snapshot and bind the same target through kind, Docker, Kubernetes, Helm and nested identity or tunnel calls. When preparing Kubernetes or Helm operations, the controller SHALL verify the selected client configuration against provider evidence and use its credentials with an explicit context. For a verified kind context, the explicitly bound context takes precedence over an unrelated current-context alias. The controller SHALL preserve the operator's credential scope, including a verified scoped kubeconfig, and refuse missing, mismatched or ambiguous context evidence. Only [init](./FR-066-cluster-infrastructure-bootstrap.md) can export kind admin credentials for cluster bootstrap. Other lifecycle routes SHALL use the verified operator configuration for API calls.

While a lifecycle mutation is in progress, the controller SHALL exclude conflicting IX lifecycle mutations for the same provider/name across config roots. A busy invocation returns a typed result before any target mutation. Nested phases share the invocation's authority. When membership or instance evidence changes during an operation, the controller SHALL stop issuing effects against stale identities. The provider defines the guarantee for direct external operations that bypass IX, including name-based deletion.

Every command that changes or deletes the state of a cluster SHALL name that cluster in its text result: init, stop, start, teardown, certificate refresh, deployment, halt, local identity and tunnel routes. A confirmation question about such a change names it too. A JSON result keeps its published members.

When cancellation reaches the controller, the controller SHALL stop scheduling effects, bound and reap started child work through the host, and distinguish observed outcomes from effects whose result is unknown. The controller SHALL retain completed external work and reread affected state on the next invocation. User refusal at a confirmation prompt follows the route's own cancellation contract.

When a `kubectl` request to the selected cluster fails and ends an init or a certificate refresh, the lifecycle controller SHALL report the error text of `kubectl` after the failed action and exit status, on one line without control characters. Other routes, including identity and tunnel routes, keep their own diagnostics. When it prepares this text, the controller SHALL replace each of these with `[redacted]`:

- every value of a Secret in the submitted manifest, in its encoded, decoded, JSON-escaped and percent-encoded forms
- the token, password and private key of the selected principal
- the rest of a line after a name such as `password`, `token`, `secret` or `authorization` and its `=` or `:`
- a line that prints an object
- the user information and the query of a URL

If the controller cannot read the submitted manifest, then it SHALL omit the error text. A text above 2,048 characters keeps its end. The error text of the other providers stays withheld.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-065-AC-1 | An omitted name selects `platform`. An explicit valid name selects exactly that cluster. Empty, option-like or malformed names cause zero provider effects. | Test |
| FR-065-AC-2 | With two contexts and an unrelated current context, lifecycle actions use the verified target. A forged canonical context for the other cluster is refused. A verified scoped alias uses only its supplied principal and receives the corresponding RBAC result. | Test |
| FR-065-AC-3 | Discovery distinguishes authoritative absence from provider failure. An unverified or replaced node ID receives zero Docker mutations. | Test |
| FR-065-AC-4 | Two concurrent mutations for one provider/name with different config roots cannot both enter execution. Cancelling the first stops new effects, reaps its child group and releases authority for an observation-led retry. | Test |
| FR-065-AC-5 | For init, stop, start, teardown, certificate refresh, deployment, halt, local identity and each tunnel route that changes cluster state, the text result names the selected cluster. Every confirmation question about such a change names it too. JSON results keep their published members. | Test |
| FR-065-AC-6 | A failed `kubectl` apply reports the action, exit status and the error text of `kubectl` on one line. The text contains no submitted Secret value, principal credential, assigned credential, printed object, or URL user information or query. With an unreadable manifest, and for a provider other than `kubectl`, the diagnostic has the action and status alone. | Test |

## Dependencies

The npm implementation uses `IX_KIND_CLUSTER_NAME` and named kind queries, while several Kubernetes calls rely on ambient current context. Rust binds the client target before dispatch. [The host contract](../host/FR-047-rust-host-contract.md) governs process supervision and exit mapping.
