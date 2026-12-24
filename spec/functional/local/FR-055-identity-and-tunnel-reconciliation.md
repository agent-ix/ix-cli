---
id: FR-055
title: "Local identity and ingress reconciliation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-044"
    type: requires
---

## Description

Local identity and tunnel controllers shall apply narrowly scoped changes against the selected cluster, with explicit intent and observable recovery after a partial operation.

## Behavior

Local identity administration resolves cluster, tenant and operation-scoped access before issuing API or pod execution calls. Preserve admin seed/reset, invites and uninvites, users, password rotate/reset, tenant selection, operator kubeconfig and email, social, registration and reset-policy configuration. Bootstrap uses elevated access only on its documented route. Normal administration uses the issued role. Credential bytes remain out of process arguments and diagnostics. Explicit one-time invitation or reset results follow their own existing delivery contract. Persist kubeconfig atomically at the requested destination with owner-only permissions. Respect the shipped command inventory and the parity record's spec-only classifications, including kubeconfig rotate.

LAN suffixes and tunnel routing use different projections. `tunnel up` reconciles cloudflared, then existing exposure intent when the API is ready. Expose and unexpose target one release and alter only the tunnel-specific chart overlay. Persist intent after successful Helm mutation. A write failure after Helm reports an incomplete operation with the affected release and leaves the prior intent durable. The next explicit operation reobserves Helm before committing reconciled intent. Preserve domain, status, first-run prompt and noninteractive refusal, missing-release skip behavior and token source rules. A standalone reconcile reports actual failed releases as non-success while the optional cluster-start hook reports a warning.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-055-AC-1 | Operator kubeconfig invokes an allowed admin operation and cannot invoke a cluster-wide operation. A wrong tenant or under-scoped request performs no unauthorized mutation. Bootstrap and recovery use their explicit privilege path. | e2e-testing |
| FR-055-AC-2 | Identity fixtures preserve scoped create, invite, revoke, reset, rotate and configuration behavior. Secrets are absent from process arguments and diagnostics and kubeconfig output retains owner-only permissions. | bdd-spec-by-example |
| FR-055-AC-3 | Tunnel expose and unexpose target the selected release without changing LAN suffixes or sibling subchart settings. A restart reuses stored intent and a missing release produces the documented skip. | bdd-spec-by-example |
| FR-055-AC-4 | A Helm failure does not record new intent. A failure during intent write after Helm yields an incomplete operation and retry converges from observed release state. Missing credentials without a terminal cause a typed refusal before any prompt or installation. | fault-injection |

## Dependencies

- [Ingress](./FR-037-multi-host-ingress-config.md), [Cloudflare exposure](./FR-038-cloudflare-tunnel-exposure.md)
- [Local identity requirements](./index.md), [operator kubeconfig](./FR-044-auth-kubeconfig-issue.md)
