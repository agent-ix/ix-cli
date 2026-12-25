---
id: FR-109
title: "Serialize and reobserve deployment targets"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-053"
    type: requires
---

# Serialize and reobserve deployment targets

## Description

When IX applies a local deployment, IX shall hold the cluster mutation guard
and reobserve the bound cluster and release before starting effects.

## Behavior

Use the same per-user mutation exclusion as kind lifecycle, keyed by the
verified Docker daemon and kind target, across IX configuration roots. Acquire
it before the authoritative apply observations and keep it through mutation
and provider shutdown. A caller already holding the guard for the same cluster
may delegate through a scoped borrow. Contention returns a busy outcome. Read
the authoritative Helm release state and needed Kubernetes resource state
under the guard. Recheck expected identity, ownership and release revision
before each release write. Reclassify a changed but still eligible release
against the same validated desired state. When the release changed between absent
and deployed since its render, refuse that release, because its validated effects
belong to the other Helm operation. Refuse a replacement cluster,
ownership conflict, or indeterminate observation. A canceled or timed-out
provider shall finish supervised cleanup before IX releases the guard.

Bind every Helm, Kubernetes and workload request to the verified immutable
kubeconfig and exact context, with typed namespace where the operation is
namespaced. The guarded Helm child may use a derived invocation kubeconfig
whose only API path reaches the same verified target through the write gate.
Bind source load to the verified kind and Docker instance. A
kubeconfig alias, ambient current context and human-readable cluster name
alone supply insufficient identity. The guard coordinates cooperating native
mutators. Helm and Kubernetes remain authoritative when observing external
writers, including the npm command.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-109-AC-1 | Concurrent native apply and lifecycle requests from different IX roots targeting the same cluster serialize or return busy. A distinct cluster with the same release name can proceed independently. A nested call uses the existing guard without a second lock acquisition. | Test |
| FR-109-AC-2 | Changing active kube context after planning never redirects a provider request. Replacing the bound cluster, making its state unobservable, or changing a release to foreign ownership after planning returns a typed refusal with no deployment effects for that target. An eligible revision change is reclassified from the new observation. | Test |
| FR-109-AC-3 | On cancellation during Helm apply, the supervised child completes cleanup before another IX mutator can acquire the guard. A retry reobserves both Helm and Kubernetes before classifying the canceled attempt. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Local cluster lifecycle and authority](./FR-053-cluster-lifecycle.md)
