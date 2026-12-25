---
id: FR-096
title: "Seed the local administrator after identity readiness"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-003"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-067"
    type: requires
  - target: "ix://agent-ix/identity/FR-017"
    type: requires
  - target: "ix://agent-ix/identity/FR-025"
    type: requires
---
# FR-096: Seed the local administrator after identity readiness

## Description

When the dedicated auth stage is selected for `ix local init`, the controller SHALL reconcile administrator bootstrap using the existing identity in-pod seed and the [bootstrap Secret contract](./auth.md).

## Behavior

Consume the verified `ix_cluster::Context` through `BootstrapServices::seed_admin` after dedicated identity deployment reports ready. Invoke the installed `identity.cli init-admin` command in `auth/identity`. Require elevated seed and Secret publication authority on this route. Bind the safe login URL before invoking seed using the [shared recovery preflight](./FR-097-recover-the-local-administrator.md). Validate the typed seed result before writing `system/admin-bootstrap` through protected stdin. Public registration settings do not control this path.

The seed needs an HTTPS public base URL, which operators configure separately from the [LAN suffixes](./FR-037-multi-host-ingress-config.md). Init renders the identity chart locally before it changes the cluster. When the rendered `identity-config` declares an `IDENTITY_PUBLIC_BASE_URL` that is not an admitted login origin, init SHALL refuse at that point and name the settings that supply one. A chart that does not declare the value in that form is left to the preflight of the deployed container.

Distinguish seed declined, seed committed, published, publication incomplete and provider outcome unknown. When identity confirms an existing administrator, a `BootstrapEvidence` result distinguishes confirmed publication, confirmed consumption and unresolved publication. Publication evidence is a record verified against the current credential generation. Consumption evidence is a durable provider observation of rotation for that generation. The host SHALL return a successful no-op for confirmed publication or consumption. If only `admin_exists` and Secret absence are observable, then the controller SHALL return nonzero with publication unresolved. Secret absence also occurs after legitimate consumption. The pinned provider offers no durable confirmation of consumption. The host retains no plaintext credential for retry.

If the seed response is missing or publication is unresolved after a possible seed commit, then the controller SHALL point to the existing administrator access check and explicit recovery when needed. Retry SHALL preserve any existing administrator and completed credential consumption.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-096-AC-1 | Fresh init records verified readiness, in-pod seed, then one Secret write with the expected data and metadata. It renders the scoped kubeconfig next step after success. | Test |
| FR-096-AC-2 | Missing readiness, missing seed/publication authority, or `--skip-auth` yields zero seed calls and bootstrap Secret writes. The skip case retains the default deployment semantics of the existing cluster controller. | Test |
| FR-096-AC-3 | Publication and consumption each yield an already-initialized result when independently observed for the same administrator and credential generation. A mismatched or unavailable generation remains unresolved. All cases cause zero Secret changes and disclose no credential. | Test |
| FR-096-AC-4 | If publication fails after seed or the exec result is lost, the result names the incomplete or unknown stage. Across fresh invocations, a failure to publish and a consumed Secret both lead to publication unresolved when the provider returns only `admin_exists` and Secret absence. Both paths make zero automatic resets and zero Secret recreations. | Test |
| FR-096-AC-5 | When the local render of the identity chart declares an HTTP public base URL, init is refused as unavailable before kind creation and any release write. The message names `domain.publicBaseUrl` and `IX_PUBLIC_BASE_URL`. The same init proceeds with an HTTPS setting, and with `--skip-auth`. | Test |

## Dependencies

- [Identity staging and defaults](./FR-067-cluster-default-services-and-admin.md) determines whether and when to invoke seed.
- [Administrator recovery](./FR-097-recover-the-local-administrator.md) owns the explicit recovery route.
