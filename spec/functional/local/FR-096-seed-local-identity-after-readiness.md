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

Consume the verified `ix_cluster::Context` through `BootstrapServices::seed_admin` after dedicated identity deployment reports ready. Invoke the installed `identity.cli init-admin` command in `auth/identity`. Require elevated seed and Secret publication authority on this route. Validate the typed seed result before writing `system/admin-bootstrap` through protected stdin. A definitive already-initialized outcome is a successful no-op when there is no known incomplete publication. Public registration settings do not control this path.

Distinguish seed declined, seed committed, published, publication incomplete and provider outcome unknown. If the seed response is missing or publication is unresolved after a possible seed commit, then the controller SHALL direct the operator to explicit recovery. Retry SHALL preserve any existing administrator and completed credential consumption.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-096-AC-1 | Fresh init records verified readiness, in-pod seed, then one Secret write with the expected data and metadata. It renders the scoped kubeconfig next step after success. | Test |
| FR-096-AC-2 | Missing readiness, missing seed/publication authority, or `--skip-auth` yields zero seed calls and bootstrap Secret writes. The skip case retains the default deployment semantics of the existing cluster controller. | Test |
| FR-096-AC-3 | An active or suspended administrator produces the confirmed already-initialized outcome and causes zero Secret changes. | Test |
| FR-096-AC-4 | If publication fails after seed or the exec result is lost, the result names the incomplete or unknown stage. A retry observes identity and the permitted bootstrap state before deciding its outcome, performs zero automatic resets and preserves an already-consumed Secret's absence. | Test |

## Dependencies

- [Identity staging and defaults](./FR-067-cluster-default-services-and-admin.md) determines whether and when to invoke seed.
- [Administrator recovery](./FR-097-recover-the-local-administrator.md) owns the explicit recovery route.
