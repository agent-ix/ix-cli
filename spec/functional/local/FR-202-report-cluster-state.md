---
id: FR-202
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

When the operator asks for cluster status, the controller shall report one state from AD-004, the reasons for it and the observations behind it. The text output, `--json` and granted module operations shall use one `ClusterStatus` type.

## Behavior

The controller shall report `absent` only when kind answered without the target. It shall report `halted` when every member exists and none runs. In both cases it exits 0 without a request to the Kubernetes API.

The controller shall report `ready` only when every member runs, the API is ready, every node is ready and no pod is unhealthy. Otherwise an observed cluster shall be `degraded` with a reason for each failed part.

A pod is unhealthy when its phase is neither `Running` nor `Succeeded`, or when it is `Running` and its `Ready` condition is not true. A pod that is being deleted shall have the reason `terminating`. A missing condition shall have the reason `unreported`.

If an observation fails, is denied or is malformed, then the controller shall report `unknown` with the stable code, keep the parts that it proved and exit 1. It shall not print a healthy summary.

If another process holds the cluster lease, then the controller shall report the holder `held` beside the observed state. The lease check returns at once and releases a lease that it obtained. So that this check cannot fail a concurrent mutation, a mutation shall retry a refused lease for up to one second before it reports `cluster_busy`.

The JSON document shall contain `schema`, `cluster`, `state`, `holder`, `reasons`, `nodes` and `unhealthy_pods`. A creation time shall be a timestamp. Only the text output shall show an age.

This requirement replaces the pod filter that [FR-071](./FR-071-cluster-health-observation.md) kept from npm.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-202-AC-1 | A pod with the phase `Running` and a false `Ready` condition appears as unhealthy. The state is `degraded` and no healthy summary is printed. | Test |
| FR-202-AC-2 | An absent target reports `absent`. A cluster with all members stopped reports `halted`. Neither sends a Kubernetes request. One stopped member of two reports `degraded`. | Test |
| FR-202-AC-3 | Deny or corrupt the member, node and pod reads in turn. Each reports `unknown` with its code, keeps the proved parts and exits 1. | Test |
| FR-202-AC-4 | Hold the lease in a second process. Status reports `held`, returns without waiting and leaves the lease with its holder. A mutation that starts during repeated status checks obtains the lease. | Test |
| FR-202-AC-5 | The CLI JSON and the result of the granted module operation are equal for the same observation. A document with an unknown member is refused by the shared decoder. | Test |

## Dependencies

- [FR-163](./FR-163-provide-local-operations.md) exposes the status to granted modules.
