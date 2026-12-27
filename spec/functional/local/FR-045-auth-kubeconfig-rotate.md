---
id: FR-045
title: "ix local auth kubeconfig rotate — Invalidate and reissue SA token"
type: FR
relationships:
  - target: "ix://agent-ix/identity/FR-034"
    type: "requires"
    cardinality: "1:1"
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-044"
    type: "extends"
    cardinality: "1:1"
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-102"
    type: "requires"
    cardinality: "1:1"
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-150"
    type: "requires"
    cardinality: "1:1"
  - target: "ix://agent-ix/auth/FR-008"
    type: "implements"
    cardinality: "1:1"
---
# FR-045: `ix local auth kubeconfig rotate` — Invalidate and reissue SA token

## Description

`ix local auth kubeconfig rotate` replaces the ServiceAccount
`system/ix-cli-admin` and its token `Secret system/ix-cli-admin-token`.
Kubernetes binds every ServiceAccount token to the account's UID, so the
replacement invalidates **all** outstanding operator-scoped kubeconfigs derived
from [FR-044](./FR-044-auth-kubeconfig-issue.md). It also invalidates every token that a kubeconfig holder
minted through TokenRequest under the [operator profile](./FR-150-verify-operator-kubernetes-profile.md).

Deleting only the Secret is not sufficient. TokenRequest tokens survive it, and
the Kubernetes token controller does not recreate a deleted Secret. It only
fills in a ServiceAccount token Secret that someone else creates.

This is the canonical revocation primitive for the operator-scoped
kubeconfig surface — there is no per-kubeconfig revocation path, since
every scoped kubeconfig shares the same SA token (auth/[FR-008](./FR-008-ix-core-tag-convention.md) Operator
Privilege Lifecycle, Recovery section).

Optionally, with `--reissue --output <path>`, the command immediately
re-runs the [FR-044](./FR-044-auth-kubeconfig-issue.md) emission path against the new Secret so
the operator does not have to invoke two commands.

## Synopsis

```
ix local auth kubeconfig rotate [--reissue --output <path>] [--force]
```

## Flags

| Flag | Required | Default | Description |
|---|---|---|---|
| `--reissue` | no | `false` | After rotation completes, emit a fresh scoped kubeconfig at `--output` using the [FR-044](./FR-044-auth-kubeconfig-issue.md) path. Requires `--output`. |
| `--output <path>` | conditional | — | Required when `--reissue` is set; same semantics as [FR-044](./FR-044-auth-kubeconfig-issue.md)'s `--output`. |
| `--force` | no | `false` | Skip the interactive confirmation prompt. Required in non-TTY contexts. |

## Behavior

1. **Admit the request.** Refuse a run that cannot ask and has no `--force`
   before any cluster request. Then require an elevated principal as
   [FR-150](./FR-150-verify-operator-kubernetes-profile.md) defines it, and the
   rights of FR-045-CON-1. With `--reissue`, also inspect the destination as
   [FR-102](./FR-102-issue-target-bound-operator-kubeconfig.md) does, with force.
2. **Confirm intent.** If `--force` is not set, prompt
   `This will invalidate ALL outstanding ix-local scoped kubeconfigs. Proceed? [y/N]`.
   Declining the prompt SHALL exit 0 with no Kubernetes-side mutation. The
   command can ask when stdin and stderr are terminals and the diagnostics are
   not JSON.
3. **Delete the ServiceAccount.** Hold the lifecycle lease of the cluster from
   here to the end. Read the ServiceAccount and the Secret. Keep
   the ServiceAccount's labels, annotations, `imagePullSecrets` and
   `automountServiceAccountToken`. Keep the Secret's labels and annotations
   except every key with the prefix `kubernetes.io/`, because the token
   controller writes those for the old account. Refuse a Secret of another type
   or for another ServiceAccount, because the token controller would not remove
   it. Delete the ServiceAccount with
   its observed UID as a precondition.
4. **Wait for the old Secret to go.** The token controller removes it
   asynchronously. Wait up to 30 seconds until the API reports the old
   ServiceAccount and the old Secret absent.
5. **Create the replacements.** Create the ServiceAccount under the same name.
   Then create `system/ix-cli-admin-token` with type
   `kubernetes.io/service-account-token`, the kept metadata and the annotation
   `kubernetes.io/service-account.name: ix-cli-admin`. The request omits
   `kubernetes.io/service-account.uid`. With the old UID there, the controller
   deletes the new Secret. Wait up to 30 seconds for the controller to fill in a
   token for the new ServiceAccount.
6. **(Optional) Reissue.** If `--reissue` was supplied, invoke the
   [FR-044](./FR-044-auth-kubeconfig-issue.md) emission path with `--output` and (implicitly) `--force` so the
   freshly-rotated kubeconfig overwrites the stale file at the same path. The
   context name is `ix-local`.

An interruption before the deletion changes nothing. After the deletion, the
command SHALL first create both replacements and only then report the
interruption, because the auth release does not work without the ServiceAccount.

The command sends each write once. Only a 4xx reply proves that a write had no
effect. After a lost reply or a 5xx reply to the deletion, the command reads the
ServiceAccount: when it is gone, the rotation continues. In every other such case
the command reports `identity_unresolved` and does not send the write again.

When the ServiceAccount is missing, one Helm upgrade with the deployed chart
version and its recorded values restores it. A second rotation then creates a
missing Secret. A deployment with IX does not restore the ServiceAccount, because
[FR-110](./FR-110-reconcile-deployment-retries.md) leaves a matching release
unchanged.

If the Secret is already absent at the start, the command uses the
ServiceAccount's labels and annotations for the new Secret, under the same
`kubernetes.io/` exclusion, and continues. A rotation that stopped between the
two create requests can therefore be repeated.

The decoded token value SHALL NOT appear in stdout, stderr, logs, or any
other output stream — same invariant as [FR-044-CON-3](./FR-044-auth-kubeconfig-issue.md).

## Errors

| Code | Trigger | Surface |
|---|---|---|
| `identity_not_found` | The ServiceAccount is missing before rotation | "The operator ServiceAccount was never provisioned or a rotation was interrupted. Restore it with `helm upgrade auth <chart> -n auth --reuse-values` and the chart version of the release, then rotate again." |
| `rotation_forbidden` | The caller lacks a right of FR-045-CON-1, or the API denies a read or the deletion | "Caller cannot replace `system/ix-cli-admin`. Re-run from an elevated kubeconfig." |
| `identity_conflict` | The Secret has another type or names another ServiceAccount | "`system/ix-cli-admin-token` is not the token Secret of `system/ix-cli-admin`. Nothing was changed." |
| `removal_timeout` | The old Secret is still present 30s after the ServiceAccount deletion | "The old token Secret was not removed within 30s. Earlier kubeconfigs are already invalid, and the operator ServiceAccount is missing. Restore it with `helm upgrade auth <chart> -n auth --reuse-values` and the chart version of the release, then rotate again." |
| `rotation_conflict` | Another writer replaced or created the ServiceAccount or the Secret first | "Another process replaced `system/ix-cli-admin` or its Secret during rotation. Earlier kubeconfigs are already invalid. Check for a running deployment, then rotate again." |
| `recreate_timeout` | No new token within 30s of creating the Secret | "The token controller did not fill the new Secret within 30s. Earlier kubeconfigs are already invalid. Check `kubectl describe sa -n system ix-cli-admin` and the controller-manager logs, then rotate again." |
| `identity_unresolved` | A write got no reply or a 5xx reply, and the ServiceAccount is not proven deleted | States which request is unresolved and whether earlier kubeconfigs are or may be invalid. "Rotate again. If the ServiceAccount is missing, that command says how to restore it." |
| `reissue_failed` | `--reissue` was set and the [FR-044](./FR-044-auth-kubeconfig-issue.md) emission step failed | Propagates the [FR-044](./FR-044-auth-kubeconfig-issue.md) error envelope; the rotation itself has already succeeded at this point, so the caller MUST treat all outstanding scoped kubeconfigs as invalid even on this error. |

## Constraints

- **FR-045-CON-1**: Before the first deletion, the command SHALL confirm `get`,
  `create` and `delete` rights on ServiceAccounts and Secrets for the two names
  in `system`. Kubernetes cannot limit `create` to a name. These rights belong to an
  elevated kubeconfig. The operator profile does not include them.
- **FR-045-CON-2**: The interactive confirmation prompt SHALL be present
  unless `--force` is set. In non-TTY contexts without `--force`, the
  command SHALL refuse to proceed (CI-safe failure). This is a spec-level
  mitigation for the irreversibility of token invalidation.
- **FR-045-CON-3**: A successful rotation followed by a failed `--reissue`
  SHALL surface as a non-zero exit, but the operator MUST be told
  explicitly that rotation succeeded and the prior scoped kubeconfigs are
  already invalid. The output SHALL NOT imply the operation can be safely
  retried as a no-op.
- **FR-045-CON-4**: The command SHALL NOT make any HTTP, HTTPS,
  WebSocket, or gRPC call to identity, auth-service, permission-service,
  or any other ix service. Only K8s API verbs against the ServiceAccount and
  the Secret, access reviews and the [FR-044](./FR-044-auth-kubeconfig-issue.md) path are permitted (matches [FR-044-CON-1](./FR-044-auth-kubeconfig-issue.md)).
- **FR-045-CON-5**: The decoded SA token SHALL NOT appear in stdout,
  stderr, logs, telemetry, audit records, process argv, or environment
  variables (matches [FR-044-CON-3](./FR-044-auth-kubeconfig-issue.md)).

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-045-AC-1 | Running without `--force` on a TTY and declining the prompt exits 0 with no deletion | Unit test (mocked prompt + kubectl) |
| FR-045-AC-2 | Running with `--force` replaces `ServiceAccount system/ix-cli-admin` with one that has a new UID and the same labels and annotations | Integration test (kind cluster) |
| FR-045-AC-3 | With `--reissue --output <path> --force`, the command SHALL emit a fresh kubeconfig at `<path>` that authenticates as `system:serviceaccount:system:ix-cli-admin` after the rotation completes | Integration test |
| FR-045-AC-4 | After rotation, a kubeconfig issued by [FR-044](./FR-044-auth-kubeconfig-issue.md) before it and an unexpired TokenRequest token minted from that kubeconfig both receive 401 from the cluster | Integration test |
| FR-045-AC-5 | If no new token appears within 30s, the command exits non-zero with the `recreate_timeout` envelope and the file at `--output` (if any) is unchanged | Unit test (mocked API never filling the Secret) |
| FR-045-AC-6 | In a non-TTY context without `--force`, the command SHALL exit non-zero with a CI-safe message naming `--force` as the bypass; no `kubectl delete` SHALL be invoked | Unit test |
| FR-045-AC-7 | When `--reissue` is passed without `--output`, the command SHALL reject with exit code 2 and message `--reissue requires --output <path>`. No Secret deletion SHALL occur. | Unit test |
| FR-045-AC-8 | The command creates the Secret itself, and it holds a token within 30s | Integration test (kind cluster) |
| FR-045-AC-9 | The token value in the new Secret differs from the pre-rotation value | Integration test (kind cluster) |
| FR-045-AC-10 | The create request for the new Secret names `ix-cli-admin` in `kubernetes.io/service-account.name` and carries no other `kubernetes.io/` key from the old Secret. Its remaining labels and annotations equal the old ones. On a real cluster the filled Secret is still present 60s later, with the new account's UID | Unit test and integration test (kind cluster) |
| FR-045-AC-11 | While a fixture still returns the old Secret, the command sends no create request. If the Secret stays for 30s, the command exits non-zero with `removal_timeout` | Unit test |
| FR-045-AC-12 | An `AlreadyExists` reply to either create request exits non-zero with `rotation_conflict` and leaves the other writer's object unchanged | Unit test |
| FR-045-AC-13 | With the Secret absent before rotation, the command completes and creates it with the ServiceAccount's labels and annotations | Unit test |
| FR-045-AC-14 | The operator principal, a caller without any one right of FR-045-CON-1, an absent ServiceAccount, a Secret for another ServiceAccount and an unusable `--output` are each refused with zero writes | Unit test |
| FR-045-AC-15 | An interruption after the deletion still creates the ServiceAccount and the Secret, and then exits 130. An interruption before the deletion sends no write | Unit test |
| FR-045-AC-16 | When the reissue fails after a completed rotation, the command exits non-zero with `reissue_failed`, states that the rotation succeeded and that earlier kubeconfigs are invalid, and leaves the file at `--output` unchanged | Unit test |
| FR-045-AC-17 | A lost reply or a 5xx reply to the deletion continues when the ServiceAccount is gone, and otherwise reports `identity_unresolved` after one request. A lost reply or a 5xx reply to a create request reports `identity_unresolved` after one request | Unit test |
| FR-045-AC-18 | The new and the old token value appear in no output, diagnostic or `argv` of a rotation | Unit test and integration test (kind cluster) |
| FR-045-AC-19 | Each error that leaves the ServiceAccount missing names the Helm upgrade of the auth release. On a cluster without the ServiceAccount, that upgrade and a second rotation produce a ServiceAccount and a filled Secret | Unit and integration test |

## Sequence

```mermaid
sequenceDiagram
    autonumber
    participant Op as Operator
    participant CLI as ix-cli
    participant K8s as kube-apiserver
    participant SAC as SA-token controller

    Op->>CLI: ix local auth kubeconfig rotate --force --reissue --output ~/.kube/ix-local.yaml
    CLI->>K8s: review the caller's principal and rights
    CLI->>K8s: read ServiceAccount and Secret metadata
    CLI->>K8s: delete ServiceAccount with UID precondition
    SAC->>K8s: remove the old Secret
    loop until absent or 30s
        CLI->>K8s: read the Secret
    end
    CLI->>K8s: create ServiceAccount, then typed token Secret
    SAC->>K8s: fill the Secret with a token for the new UID
    loop until token present or 30s
        CLI->>K8s: read the Secret
    end
    K8s-->>CLI: new token
    CLI->>K8s: (FR-044 path) get secret + config view
    CLI-->>Op: wrote fresh kubeconfig, all prior scoped kubeconfigs are now invalid
```

## Dependencies

- Upstream: identity/[FR-034](./FR-034-refresh-changed-output.md), [FR-044](./FR-044-auth-kubeconfig-issue.md) (issue path reused for `--reissue`),
  auth/[FR-008](./FR-008-ix-core-tag-convention.md) (Operator Privilege Lifecycle Recovery section names this
  command as the canonical revocation primitive).

## Out of scope

- Per-kubeconfig revocation (impossible with shared SA-token model).
- Bound-token rotation via projected SA tokens (tracked as a follow-up
  FR alongside the broader bound-token migration).
