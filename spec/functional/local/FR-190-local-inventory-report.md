---
id: FR-190
title: "Report the running local cluster as JSON"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-005"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-071"
    type: requires
---

## Description

When the operator invokes `ix local status --json` or `ix local list --json`, the controller SHALL write one report of what is running in the verified selected cluster, using read-only observations.

## Outputs

The report follows [the published schema](../../../docs/schemas/local-report.schema.json): `schema_version`, `cluster` (name and `reachable`, `absent` or `unreachable` state) and `apps`. Each app has a name, namespace, chart version, images with digests, health (`healthy`, `degraded`, `stopped` or `unknown`), storage volumes and addresses.

Every part that depends on an observation is either `read` with its value or `unreadable` with a reason from a closed set.

## Behavior

The app name SHALL be the Helm release name of its workloads, else their `app.kubernetes.io/instance` label, else the workload name. Deployments, stateful sets and daemon sets with the same namespace and name form one app.

If an observation fails or cannot be decoded, then the report SHALL mark each dependent part `unreadable`, and SHALL NOT present it as an empty list or as healthy.

The controller SHALL NOT read Secrets or ConfigMaps, and SHALL NOT report environment values or chart values.

The controller SHALL exit 0 when every part was read, and SHALL exit 1 after writing the report when any part was unreadable.

Without `--json`, both commands keep their existing output. `ix local list --json` SHALL refuse the catalog options `--refresh`, `--role`, `--category` and `--tag`.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-190-AC-1 | `ix local status --json` and `ix local list --json` write the same report shape, and it conforms to the published schema. | Test |
| FR-190-AC-2 | Each observed app reports its name, namespace, chart version, image digests, health, volumes and addresses. | Test |
| FR-190-AC-3 | An absent or unreachable cluster reports `apps` as `unreadable` and exits 1. | Test |
| FR-190-AC-4 | A failed pod, volume claim, service or ingress observation marks only the dependent parts `unreadable`, and a failed workload observation marks `apps` `unreadable`. | Test |
| FR-190-AC-5 | The report holds no Secret data, environment value or chart value, and no Secret or ConfigMap is requested. | Test |
