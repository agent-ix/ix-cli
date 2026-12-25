---
id: FR-185
title: "Run a command in a throwaway local environment"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-184"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-181"
    type: requires
---
# FR-185: Run a command in a throwaway local environment

## Description

The `ix local ephemeral run` command SHALL create a uniquely named cluster, bring up a named profile, run the given command against it and delete the cluster.

## Behavior

`ix local ephemeral run --profile PUBLISHER/MODULE:NAME [--timeout SECONDS] [--keep] [--logs-dir DIR] -- COMMAND...`

The cluster name is `ix-e2e-` followed by random hexadecimal digits. Its ports are chosen by `auto` (FR-184). Its kubeconfig is a private file, so the operator's kubeconfig is not changed. The command receives `KUBECONFIG`, `IX_KIND_CLUSTER_NAME`, `IX_KUBE_CONTEXT`, `IX_CLUSTER_HTTP_URL` and `IX_CLUSTER_HTTPS_URL`. The URLs are on the loopback address. Child processes get no standard input. Settings, installed modules and stored registry credentials are the operator's.

Before any provider effect the run writes an ownership record under `~/.cache/ix/ephemeral/<name>` and holds its lock. The environment moves through these states.

| State | Next |
|---|---|
| `Reserved` | `Creating` |
| `Creating` | `Deploying`, or `Collecting` on failure |
| `Deploying` | `Running`, or `Collecting` on failure |
| `Running` | `Deleting` or `Retaining` on success, `Collecting` on failure |
| `Collecting` | `Deleting` or `Retaining` |
| `Deleting` | `Deleted`, or `Leftover` when deletion fails |
| `Retaining` | `Retained` |

Each transition is reported as a typed event on standard error. A failure, the time limit, SIGINT and SIGTERM stop the current child process group and lead to teardown. `--keep` selects `Retaining`. Teardown ignores further interrupts.

The cluster has its own host data directory (FR-184), which is removed with it. On failure, pod status and pod logs are saved to the log folder with cluster Secret values and credential assignments removed. The command's exit code is the run's exit code. A time limit yields 124 and an interrupt 130.

`ix local ephemeral cleanup` deletes each recorded cluster whose lock no running process holds, against the Docker daemon the record names. A cluster without an ownership record is never deleted by this command. A failed deletion keeps the record.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-185-AC-1 | A successful run passes the states in order and deletes the cluster once. | Test |
| FR-185-AC-2 | A failure in creating, deploying or running, a time limit and an interrupt each collect diagnostics and delete the cluster once. A panic in a stage still deletes it. | Test |
| FR-185-AC-3 | `--keep` leaves the cluster and its record. A failed deletion reports `Leftover` and keeps the record. | Test |
| FR-185-AC-4 | Cleanup selects only records with an `ix-e2e-` name whose lock is free. | Test |
| FR-185-AC-5 | Saved diagnostics contain neither a cluster Secret value nor a password, token or authorization value. | Test |

## Dependencies

- [FR-184](./FR-184-cluster-host-ports.md) chooses free host ports.
- [FR-181](./FR-181-plan-installed-profiles.md) deploys the selected profile.
