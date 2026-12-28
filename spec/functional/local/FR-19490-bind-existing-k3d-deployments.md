---
id: FR-19490
title: "Bind release operations to an existing k3d cluster"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-001"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-109"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-181"
    type: requires
---

## Description

When an operator explicitly selects an existing k3d cluster, IX SHALL bind
installed module deployments and exact release removal to that cluster on the
local Docker daemon.

## Behavior

- `IX_K3D_CLUSTER_NAME` selects an exact cluster for `ix local up` with
  `--profile`, `--bundle` or `--server` and for `ix local release remove`.
  IX SHALL refuse conflicting kind selection, tunnel exposure, and other
  `ix local` routes with this selector.
- IX SHALL verify the selected cluster's running server, agent and optional
  load balancer containers by Docker identity, k3d labels and member names.
  The Kubernetes API must have one publishing member, with the local
  address and port verified against Docker's binding of container port 6443.
- IX SHALL require one absolute `KUBECONFIG` path with the current
  context `k3d-<name>`, inline authentication, and a CA matching the public
  server CA of the selected cluster's first server. IX SHALL connect through
  loopback, including when Docker publishes the API on a wildcard address.
- IX SHALL preserve the captured principal and API authority in an
  invocation-owned kubeconfig. IX SHALL recheck the cluster membership and
  authority under the deployment guard before admitting a release mutation.
- IX SHALL use the chosen cluster's site values at
  `<IX config root>/clusters/k3d/<name>/values.d`. This provider-specific
  directory SHALL not overlap the existing Kind values directory. IX SHALL omit the kind
  host mount defaults and kind ingress certificate management for this cluster.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-19490-AC-1 | An explicit k3d request with a running local cluster, matching port and CA, and one matching current context captures the supplied inline principal and the exact Docker container IDs. A wildcard API address is bound through loopback. | Test |
| FR-19490-AC-2 | Missing, stopped, foreign or ambiguous membership, an unmatched endpoint or CA, a different current context, and replacement between planning and apply return a typed refusal before any release write. | Test |
| FR-19490-AC-3 | `ix local up` previews and applies a selected installed module on the opted-in cluster and exact release removal reaches that same cluster. A conflicting kind selection, source or exposure request, and a cluster lifecycle request with the k3d selector are refused. | Test |

## Dependencies

- [Deployment guard and authority recheck](FR-109-serialize-deployment-apply.md)
- [Installed module chart planning and admission](FR-181-plan-installed-profiles.md)
