---
id: FR-053
title: "Local cluster targeting, bootstrap and recovery"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-036"
    type: requires
---

## Description

The local lifecycle controller shall preserve the shipped kind cluster operations and reconcile only the selected IX cluster and resources it owns.

## Behavior

A validated cluster target includes kind name, canonical kube context, node ownership, namespace defaults, mount bindings and certificate selection. `local init` preflights provider and credential requirements, creates or resumes kind, waits for the Kubernetes API, reconciles managed infrastructure and deploys the selected core services. The dedicated identity deployment and seeding stage follows the legacy `--skip-auth` rules. Preserve credential reconfiguration and inclusion/exclusion flags. When the bootstrap credential broker needs to provision or reconfigure a stored registry credential, it checks [write authority](../secrets/FR-080-shared-age-store.md) before prompting or publishing. A shared-age refusal stops bootstrap before kind cluster creation, Kubernetes reconciliation, release deployment and administrator seeding. Read-only preflight observations are permitted. Each stage reports completed, failed or skipped state. On retry inspect kind, Kubernetes and releases before replaying missing stages.

`cluster stop` pauses owned nodes and retains workloads and mounted data. `cluster start` resumes them, checks API availability and triggers configured tunnel reconciliation after readiness. An optional tunnel-start failure is a warning on successful cluster start. `cluster status` observes readiness without mutation. `refresh-cert` updates only the addressed managed certificate and applicable trust state. `cluster down` removes the selected cluster after the legacy confirmation and cluster-name gate or its explicit bypass. The teardown is idempotent when absent. Keep workload halt separate.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-053-AC-1 | A fresh init uses the selected mount, namespace and default service profile. Repeating init after a forced post-create failure reuses the cluster and resumes missing stages. | fault-injection |
| FR-053-AC-2 | Init preserves credential reconfiguration, include/exclude filters and the legacy `--skip-auth` behavior. It seeds the administrator only when the dedicated stage is selected and healthy. | bdd-spec-by-example |
| FR-053-AC-3 | Stop/start preserves test data and scope. Status and certificate refresh address the chosen cluster and resource. A tunnel auto-start failure leaves successful start status intact. | bdd-spec-by-example |
| FR-053-AC-4 | Decline and cluster-name mismatch cause zero delete calls. An explicit bypass uses kind deletion on the selected cluster only. Repeated teardown of an absent cluster succeeds without deletion. | bdd-spec-by-example |
| FR-053-AC-5 | A recording init that requires stored registry credential setup with shared age selected receives `secret_shared_age_read_only` and publishes no credential. It records no kind creation, Kubernetes mutation, release deployment or administrator seed. A wired host run observes the same refusal through the native route. | bdd-spec-by-example |

## Dependencies

- [Cluster bootstrap](./FR-005-cluster-up.md), [teardown](./FR-006-cluster-down.md), and [status](./FR-007-cluster-status.md)
- [Stop and start](./FR-036-cluster-stop-start.md)
- [Destructive confirmation](../../non-functional/local/NFR-002-destructive-operation-confirmation.md)
