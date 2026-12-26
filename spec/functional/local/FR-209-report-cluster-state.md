---
id: FR-209
title: "Report the state of the selected cluster"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-071"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-004"
    type: references
---

# Report the state of the selected cluster

## Description

When the operator asks for local status, the controller shall report one cluster state from AD-004, the reasons for it and the observations behind it.

## Behavior

This requirement owns the cluster states and the exit rule of every local status command. The shared type is `ClusterStatus` with the members `name`, `state`, `holder`, `reasons`, `nodes` and `unhealthy_pods`. `ix local status --json`, `ix local cluster status --json` and `ix local list --json` write one document, `LocalReport`. Its member `cluster` is `ClusterStatus`. Its member `apps` holds one state of [FR-210](./FR-210-report-release-state.md) for each app. No command writes another local status document. The local inventory requirement owns the other members of an app.

The controller shall report `absent` only when kind answered without the target. It shall report `halted` when every member exists and none runs. In both cases it sends no request to the Kubernetes API, and `apps`, `nodes` and `unhealthy_pods` are `not_read` with the reason `cluster_absent` or `cluster_halted`. A part that is `not_read` is neither empty nor failed.

The controller shall report `ready` only when every member runs, the API is ready, every node is ready and no pod is unhealthy. Otherwise an observed cluster is `degraded` with a reason for each part that is not ready.

A pod is unhealthy when its phase is neither `Running` nor `Succeeded`, or when it is `Running` and its `Ready` condition is not true. A pod that is being deleted has the reason `terminating`. A missing condition has the reason `unreported`. A member without a node of its name counts as a node that is not ready.

If a cluster observation fails, is denied or is malformed, then the controller shall report `unknown` with its reason and stable code and keep the parts that it proved. If a later read of an app part fails, then the controller shall mark only this part `unreadable`.

A report is incomplete only when a read failed. The controller shall write an incomplete report and exit 1. It shall exit 0 for every complete report, whether the state is `absent`, `halted`, `degraded` or `ready`. The exit status covers the whole document and not only the member `state`. A `ready` cluster with an unreadable app part therefore exits 1. The text output follows the same rule and prints a healthy summary only for `ready`.

If another process holds the cluster lease, then the controller shall report the holder `held` beside the observed state. The lease check returns at once and releases a lease that it obtained. So that this check cannot fail a concurrent mutation, a mutation shall retry a refused lease for up to one second before it reports `cluster_busy`.

The JSON document contains a creation time as a timestamp. Only the text output shows an age.

The version 1 result of `ix.local.status` keeps the exact fields of [FR-163](./FR-163-provide-local-operations.md). The host projects it from `ClusterStatus`. If the state is `absent`, `halted` or `unknown`, then the operation ends with `operation_failed`.

This requirement replaces the pod filter that [FR-071](./FR-071-cluster-health-observation.md) kept from npm.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-209-AC-1 | A pod with the phase `Running` and a false `Ready` condition appears as unhealthy. The state is `degraded`, no healthy summary is printed, and text and JSON exit 0. | Test |
| FR-209-AC-2 | An absent target reports `absent`. A cluster with all members stopped reports `halted`. Both send no Kubernetes request, report the other parts as `not_read` and exit 0. One stopped worker beside a running control plane reports `degraded` and exits 0. A stopped control plane beside a running worker reports `unknown` with `api_unreadable` and exits 1. | Test |
| FR-209-AC-3 | Deny or corrupt the member, node and pod reads in turn. Each reports `unknown` with its reason and code, keeps the proved parts and exits 1. A failed read of one app part marks only that part `unreadable` and exits 1. | Test |
| FR-209-AC-4 | Hold the lease in a second process. Status reports `held`, returns without waiting and leaves the lease with its holder. A mutation that starts during repeated status checks obtains the lease. | Test |
| FR-209-AC-5 | The three commands write the same `LocalReport` for one observation. A document with an unknown member is refused by the shared decoder. | Test |
| FR-209-AC-6 | A granted `ix.local.status` of a ready and of a degraded cluster returns exactly the version 1 fields of FR-163, and the values equal those of `ClusterStatus`. An absent cluster gives `operation_failed`. | Test |

## Dependencies

- [FR-163](./FR-163-provide-local-operations.md) exposes the status to granted modules.
