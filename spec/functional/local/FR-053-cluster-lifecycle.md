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

When the bootstrap credential broker needs to provision or reconfigure a stored registry credential, it SHALL check [write authority](../secrets/FR-080-shared-age-store.md) before prompting or publishing. A shared-age refusal SHALL stop bootstrap before kind cluster creation, Kubernetes reconciliation, release deployment and administrator seeding. Read-only preflight observations are permitted.

| Route | Owning contracts |
|---|---|
| `ix local init` | [Infrastructure and partial bootstrap](./FR-066-cluster-infrastructure-bootstrap.md), [default releases and administrator bootstrap](./FR-067-cluster-default-services-and-admin.md) |
| `ix local cluster stop`, `ix local cluster start` | [Node power and optional tunnel startup](./FR-068-cluster-node-power.md) |
| `ix local cluster down` | [Target-scoped confirmation and teardown](./FR-069-cluster-teardown-authority.md) |
| `ix local cluster refresh-cert` | [Managed leaf certificate reconciliation](./FR-070-cluster-certificate-refresh.md) |
| `ix local cluster status`, `ix local status` | [Read-only cluster health](./FR-071-cluster-health-observation.md) |

The lifecycle controller reaches credentials, deployment, identity and tunnels through injected providers. Each provider owner composes its implementation into the native route and carries the acceptance criteria for that composition.

| Native composition | Owning criteria | Ticket |
|---|---|---|
| Profile mounts, credential session and default releases behind `ix local init` | [FR-054-AC-5, FR-054-AC-6](./FR-054-deployment-planning-and-recovery.md) | [AGE-2351](https://linear.app/agent-ix/issue/AGE-2351) |
| Dedicated identity deployment and administrator seed behind `ix local init` | [FR-055-AC-6](./FR-055-identity-and-tunnel-reconciliation.md) | [AGE-2353](https://linear.app/agent-ix/issue/AGE-2353) |
| Tunnel reconciliation behind `ix local cluster start` | [FR-055-AC-7](./FR-055-identity-and-tunnel-reconciliation.md) | [AGE-2354](https://linear.app/agent-ix/issue/AGE-2354) |
| Live two-cluster evidence for every route | [IT-003](../../integration/IT-003-local-environment-lifecycle.md) | [AGE-2360](https://linear.app/agent-ix/issue/AGE-2360) |

[AGE-2352](https://linear.app/agent-ix/issue/AGE-2352) supplies the live release provider that both init compositions consume: guarded Kubernetes writes, credential materialization, workload observation, execution of the default selection and reconciliation of the dedicated `auth/identity` release. It owns none of the init criteria in the table. AGE-2351 and AGE-2353 stay open until their criteria hold in the native route with that provider.

While a required init provider is absent from the installation, `ix local init` SHALL refuse with a typed unavailable result before cluster effects. While the tunnel provider is absent, an enabled automatic start SHALL report a typed unavailable warning and keep the successful start result.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-053-AC-1 | With injected providers, fresh init uses the selected mount and enters the release stage after infrastructure completes. Retry after a post-create failure reuses the observed cluster instance and completes the missing infrastructure and release stages. | fault-injection |
| FR-053-AC-2 | With injected providers, a permitted forced credential reconfiguration binds one fresh credential for init. Include and exclude filters select the normal release set. The administrator seed runs only after the selected dedicated identity stage is healthy. | bdd-spec-by-example |
| FR-053-AC-3 | With an unrelated current kube context, stop/start keeps the member identities of the verified target and issues only power changes to them. The status controller and certificate refresh operate on that same target. An optional tunnel auto-start failure leaves successful start status intact. | bdd-spec-by-example |
| FR-053-AC-4 | Decline, cluster-name mismatch and failed provider inventory make zero delete calls. An explicit bypass acts only on the selected kind cluster. Repeated teardown of a proven absent cluster succeeds without deletion. | bdd-spec-by-example |
| FR-053-AC-5 | A recording init that requires stored registry credential setup with shared age selected receives `secret_shared_age_read_only` and publishes no credential. It records no kind creation, Kubernetes mutation, release deployment or administrator seed. A wired host run observes the same refusal through the native route. | bdd-spec-by-example |

## Dependencies

- [Application architecture](../../assurance/AD-001-ix-application.md)
- [Deployment planning and recovery](./FR-054-deployment-planning-and-recovery.md)
- [Identity and tunnel reconciliation](./FR-055-identity-and-tunnel-reconciliation.md)
- [Real local lifecycle evidence](../../integration/IT-003-local-environment-lifecycle.md)
