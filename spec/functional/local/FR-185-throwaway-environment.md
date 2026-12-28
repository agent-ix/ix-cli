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

`ix local ephemeral run --profile PUBLISHER/MODULE:NAME [--timeout SECONDS] [--keep] [--skip-auth] [--logs-dir DIR] -- COMMAND...`

The cluster name is `ix-e2e-` followed by random hexadecimal digits. Its ports are chosen by `auto` (FR-184). Its kubeconfig is a private file, so the operator's kubeconfig is not changed. The command receives `KUBECONFIG`, `IX_KIND_CLUSTER_NAME`, `IX_KUBE_CONTEXT`, `IX_CLUSTER_HTTP_URL` and `IX_CLUSTER_HTTPS_URL`. The URLs are on the loopback address. The command also finds `kind`, `kubectl` and `helm` in its `PATH` ([FR-216](./FR-216-supply-cluster-tools.md)). Child processes get no standard input. Settings, installed modules and stored registry credentials are the operator's: every child reads the configuration root that the run selected, and `--no-project-config` applies to every stage. `--skip-auth` creates the cluster without the identity service, as `ix local init --skip-auth` does, for a profile that does not need it.

Before any provider effect the run resolves the Docker endpoint and daemon ID, writes them with the cluster name to an ownership record under `~/.cache/ix/ephemeral/<name>`, and holds its lock. Every child uses that endpoint, whatever Docker context is selected later. The environment moves through these states.

| State | Next |
|---|---|
| `Reserved` | `Creating` |
| `Creating` | `Deploying`, or `Collecting` on failure |
| `Deploying` | `Running`, or `Collecting` on failure |
| `Running` | `Deleting` or `Retaining` on success, `Collecting` on failure |
| `Collecting` | `Deleting` or `Retaining` |
| `Deleting` | `Deleted`, or `Leftover` when the cluster is not proven gone or its host data remains |
| `Retaining` | `Retained` |

Each transition is reported as a typed event on standard error. A failure, the time limit, SIGINT and SIGTERM stop the current child process group and lead to teardown. `--keep` selects `Retaining`. Teardown ignores further interrupts.

The cluster has its own host data directory (FR-184). No child inherits `IX_VAULT_KEYS_DIR`, `IX_PAPERCLIP_DATA_DIR`, `IX_PAPERCLIP_DB_DIR` or `IX_AGE_VAULT_DATA_DIR`, because these name the data of the everyday cluster. On failure, pod status and pod logs are saved to the log folder with cluster Secret values and credential assignments removed. A Secret value is also removed where a text writes it with JSON escapes or percent encoding. A value shorter than four characters is removed where no letter or digit adjoins it, so that it does not erase parts of other words. Runs at the same time have their own cluster, ports, kubeconfig and host data. The command's exit code is the run's exit code. A time limit yields 124 and an interrupt 130.

Deletion is complete only when the recorded daemon answers with the recorded ID, that daemon no longer lists the cluster, and the host data directory is gone. A container can own files in that directory that the operator cannot delete. The host then removes them through a container of the cluster's node image, without network access. If anything remains, then the host shall keep the record and report the reason, with the path of remaining host data.

`ix local ephemeral cleanup` deletes each recorded cluster whose lock no running process holds, against the Docker daemon the record names. Inherited Docker variables have no effect on it. An interrupt does not stop the removal of a cluster. If another one is left, then cleanup exits 130 before it. A cluster without an ownership record is never deleted by this command.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-185-AC-1 | A successful run passes the states in order and deletes the cluster once. | Test |
| FR-185-AC-2 | A failure in creating, deploying or running, a time limit and an interrupt each collect diagnostics and delete the cluster once. A panic in a stage still deletes it. The time limit and an interrupt also end the descendants of the command, and the run exits 124 and 130. | Test |
| FR-185-AC-3 | `--keep` leaves the cluster and its record. A failed deletion reports `Leftover` and keeps the record. | Test |
| FR-185-AC-4 | Cleanup selects only records with an `ix-e2e-` name whose lock is free. | Test |
| FR-185-AC-5 | The log folder holds the pod status and the log of each pod whose log can be read. If the Secrets cannot be read, then nothing is saved. Saved diagnostics contain neither a cluster Secret value nor a password, token or authorization value. A secret shorter than four Unicode characters is removed where it is not immediately adjacent to a Unicode letter or digit; an underscore does not make it part of a word, and an adjacent letter or digit preserves the surrounding word. JSON-escaped and percent-encoded forms are removed too. | Test |
| FR-185-AC-6 | With another daemon at the recorded endpoint, cleanup reports the cluster as not deleted, exits nonzero and keeps the record. With another Docker variable in its environment, it still uses the recorded endpoint. | Test |
| FR-185-AC-7 | Host data that remains after the cluster is gone keeps the record, and the report names its path. | Test |
| FR-185-AC-8 | The children receive the selected configuration root and `--no-project-config`, the init stage receives `--skip-auth`, and none of the four data directory variables. | Test |
| FR-185-AC-9 | Two runs at the same time each reach their own cluster, and the end of one leaves the cluster of the other answering. | Test |
| FR-185-AC-10 | Without `--skip-auth`, the default releases and the identity service come from the registry, and the command gets an answer from the identity service at the HTTPS port of `IX_CLUSTER_HTTPS_URL`. | Test |

## Dependencies

- [FR-184](./FR-184-cluster-host-ports.md) chooses free host ports.
- [FR-181](./FR-181-plan-installed-profiles.md) deploys the selected profile.
