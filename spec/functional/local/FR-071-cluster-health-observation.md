---
id: FR-071
title: "Observe the selected cluster's health without mutation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-005"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-007"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
---

## Description

When the operator invokes `ix local cluster status` or `ix local status`, the controller SHALL report node readiness and pod health for the verified selected cluster using read-only observations.

## Outputs

`ClusterHealth` contains node rows and unhealthy pod rows for the selected target. Node fields are name, control-plane/worker role, readiness and age since creation. The shipped role projection uses presence of a `NoSchedule` taint for control-plane. Pod fields are namespace, name, phase (with an unknown case) and summed container restarts. A missing or non-true node Ready condition yields NotReady. A pod phase of Running or Succeeded is omitted from unhealthy rows, preserving the shipped phase-based filter.

## Behavior

The status controller SHALL bind node and all-namespace pod reads to the same selected kube context. It SHALL render the node table on successful observation and include the unhealthy-pod table when there are unhealthy rows. When an authoritative pod list yields no unhealthy rows, the controller SHALL show the shipped healthy summary. If the API is unreachable, access is denied or a response cannot be decoded, then the controller SHALL report the failed observation and return exit 1. An unavailable pod list is never evidence of healthy pods.

The controller SHALL neither change kubeconfig nor start nodes, alter releases, write certificates, or run optional tunnel reconciliation.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-071-AC-1 | Both status routes select the same target and show identical node readiness and unhealthy pod data. A Running pod and a Succeeded pod are omitted. A Pending pod appears with namespace, name, phase and summed restarts. | Test |
| FR-071-AC-2 | A target with no unhealthy pods prints the shipped healthy summary. An unavailable, denied or malformed node or pod response exits 1 with an observation failure. Neither case emits any mutating request. | Test |
| FR-071-AC-3 | With the unrelated cluster current, status only reads the bound target and does not modify kubeconfig or the other cluster. | Test |

## Dependencies

[FR-202](./FR-202-report-cluster-state.md) replaces the phase-only pod filter and the healthy summary of FR-071-AC-1 and FR-071-AC-2.

The two npm routes call `cluster-status.tsx` with ambient kubeconfig. Rust shares the status projection while binding both routes to the verified local target.
