---
id: FR-190
title: "Report the apps of the local cluster as JSON"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-005"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-209"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-210"
    type: requires
---

# Report the apps of the local cluster as JSON

## Description

When the operator asks for local status as JSON, the controller shall list each app of the selected cluster with its name, namespace, version, images, volumes and addresses.

## Behavior

[FR-209](./FR-209-report-cluster-state.md) owns the document `LocalReport`, the cluster state, the commands that write the document and their exit codes. [FR-210](./FR-210-report-release-state.md) owns the state of an app. This requirement owns the other members of an app.

The document follows [the published schema](../../../docs/schemas/local-report.schema.json).

The name of an app is the Helm release name of its workloads, else their `app.kubernetes.io/instance` label, else the workload name. Deployments, stateful sets and daemon sets with the same namespace and name form one app.

The pods and replica sets of a workload are the objects in its namespace that satisfy its whole selector, both `matchLabels` and `matchExpressions`, by the Kubernetes rules.

Each value that depends on an observation has one of these forms:

- `read` with the value.
- `not_read` with the reason `cluster_absent` or `cluster_halted`. The controller sent no request.
- `not_stated` with the reason `not_reported` or `ambiguous`. The read succeeded, and the objects state no value or more than one value.
- `unreadable` with the reason `cluster_unreadable`, `query_failed` or `malformed`. The read failed.

If a read fails or cannot be decoded, then the controller shall mark each value that depends on it `unreadable`. It shall not present that value as an empty list. Only an `unreadable` value makes the report incomplete.

The controller shall not read Secrets or ConfigMaps. The report shall not contain environment values or chart values.

Without `--json`, `ix local list` keeps its catalog output. `ix local list --json` shall refuse the catalog options `--refresh`, `--role`, `--category` and `--tag`.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-190-AC-1 | Reports of a ready, a halted and an unreadable cluster conform to the published schema. | Test |
| FR-190-AC-2 | Each observed app reports its name, namespace, chart version, image digests, volumes and addresses. | Test |
| FR-190-AC-3 | An app without a chart label reports its version as `not_stated`, and the report stays complete. | Test |
| FR-190-AC-4 | A failed pod, volume claim, service or ingress read marks only the dependent values `unreadable`. A failed workload read marks `apps` `unreadable`. | Test |
| FR-190-AC-5 | The report contains no environment value or chart value, and no Secret or ConfigMap is requested. | Test |
| FR-190-AC-6 | After a cluster is deleted, created again and only part of its apps deployed again, the report lists exactly those apps. | Test |
| FR-190-AC-7 | Each operator of `matchExpressions` selects the objects that Kubernetes selects. A workload that selects its pods only by expressions reports the same digests, volumes and state as one that selects them by labels. | Test |

## Dependencies

- [FR-065](./FR-065-cluster-target-authority.md) verifies the selected cluster.
