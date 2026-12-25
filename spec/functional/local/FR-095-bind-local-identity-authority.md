---
id: FR-095
title: "Bind local identity operations to the selected authority"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: requires
  - target: "ix://agent-ix/identity/FR-034"
    type: requires
---
# FR-095: Bind local identity operations to the selected authority

## Description

When a local identity invocation requests a mutation, the Rust host SHALL bind the operation to the verified cluster, selected principal and required operation authority before issuing it.

## Behavior

The target is the [verified cluster context](./FR-065-cluster-target-authority.md), including its endpoint, trust and selected principal. Namespace and workload selectors are fixed by the operation. For scoped account and membership routes, a `TenantGrant` binds that target, the verified service subject, the allowed operation and the authorized tenant UUID. Platform-wide authority requires a separately verified grant. A context name, ambient service login or token-shaped input confers no authority.

The host SHALL preflight the route's required capabilities before the first mutation. Admission distinguishes scoped accounts and membership operations, user self-rotation, identity configuration, kubeconfig issuance, administrator bootstrap and administrator recovery. The host SHALL keep the chosen Kubernetes and service authorities through the invocation, including observations and recovery. If the required authority cannot be verified, then the host SHALL return a typed refusal without mutation, transport fallback, principal substitution or promotion.

The scoped provider admitted under [FR-152](./FR-152-admit-scoped-identity-provider.md) SHALL enforce the grant when resolving or reading an account and when committing its mutation. It SHALL limit membership reads to the authorized tenant unless an explicit platform-wide grant applies. If a provider only verifies endpoint scope, cannot bind an existing account to the tenant, or only offers unrestricted membership reads, then the host SHALL refuse that provider before dispatch. The host SHALL also reject a result that contradicts the verified grant before rendering it. A client-side filter or check separately made before a write does not establish the provider's authorization boundary.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-095-AC-1 | The same-name context on a second cluster is refused before a mutation. A verified alias sends every step with the same captured endpoint, trust and principal, even after the caller changes ambient kubeconfig. | Test |
| FR-095-AC-2 | A tenant-scoped fixture principal performs an allowed account operation. The same principal with the correct operation scopes cannot refresh or revoke a foreign invite, reset a foreign account, or receive foreign account or membership data. An account moved between admission and mutation produces zero unauthorized writes. Cluster-wide, other-namespace and administrator recovery requests are denied. | Test |
| FR-095-AC-3 | Missing, denied or incompatible provider authority returns a route-specific nonzero preflight result, with no fallback to a different kubeconfig, generic exec, optional login or broader token. | Test |
| FR-095-AC-4 | Without any optional service-auth session, the scoped fixture and separately selected recovery fixture each reach their admitted routes. Service-auth metadata and stored tokens receive zero reads or writes. | Test |

## Dependencies

- [Cluster targeting](./FR-065-cluster-target-authority.md) supplies the target and verified context.
- [Operator profile](./FR-150-verify-operator-kubernetes-profile.md), [grant exchange](./FR-151-exchange-scoped-operator-grant.md) and [provider admission](./FR-152-admit-scoped-identity-provider.md) define how the scoped grant is obtained.
- [Local identity reconciliation](./FR-055-identity-and-tunnel-reconciliation.md) sets the authority and recovery obligations.
