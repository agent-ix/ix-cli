---
id: FR-053
title: "Local cluster targeting, bootstrap and recovery"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-066"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-067"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-068"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-069"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-070"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-071"
    type: references
---

## Description

The local lifecycle controller SHALL preserve the shipped kind cluster routes and constrain their effects to the verified target and the resources each route owns.

## Behavior

The [cluster authority contract](./FR-065-cluster-target-authority.md) governs every route. kind and Docker supply member and power evidence. Kubernetes supplies API and resource evidence. Helm supplies release evidence. A retry binds the target again and uses those observations to decide which effects to resume.

| Route | Owning contracts |
|---|---|
| `ix local init` | [Infrastructure and partial bootstrap](./FR-066-cluster-infrastructure-bootstrap.md), [default releases and administrator bootstrap](./FR-067-cluster-default-services-and-admin.md) |
| `ix local cluster stop`, `ix local cluster start` | [Node power and optional tunnel startup](./FR-068-cluster-node-power.md) |
| `ix local cluster down` | [Target-scoped confirmation and teardown](./FR-069-cluster-teardown-authority.md) |
| `ix local cluster refresh-cert` | [Managed leaf certificate reconciliation](./FR-070-cluster-certificate-refresh.md) |
| `ix local cluster status`, `ix local status` | [Read-only cluster health](./FR-071-cluster-health-observation.md) |

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-053-AC-1 | Fresh init uses the selected mount and default service profile, including chart namespace selection. Retry after a post-create failure reuses the observed cluster instance and completes the missing infrastructure and release stages. | fault-injection |
| FR-053-AC-2 | A permitted forced credential reconfiguration binds a fresh credential for init. Include and exclude filters select the normal release set. The administrator seed runs only after the selected dedicated identity stage is healthy. | bdd-spec-by-example |
| FR-053-AC-3 | Stop/start preserves data in the verified target even with an unrelated current kube context. Both status routes and certificate refresh operate on that same target. An optional tunnel auto-start failure leaves successful start status intact. | bdd-spec-by-example |
| FR-053-AC-4 | Decline, cluster-name mismatch and failed provider inventory make zero delete calls. An explicit bypass acts only on the selected kind cluster. Repeated teardown of a proven absent cluster succeeds without deletion. | bdd-spec-by-example |

## Dependencies

- [Application architecture](../../assurance/AD-001-ix-application.md)
- [Deployment planning and recovery](./FR-054-deployment-planning-and-recovery.md)
- [Identity and tunnel reconciliation](./FR-055-identity-and-tunnel-reconciliation.md)
- [Real local lifecycle evidence](../../integration/IT-003-local-environment-lifecycle.md)
