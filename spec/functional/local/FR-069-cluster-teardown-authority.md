---
id: FR-069
title: "Authorize deletion of exactly the selected kind cluster"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-004"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-006"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/non-functional/local/NFR-002"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
---

## Description

When the operator runs `ix local cluster down`, the controller SHALL require target-scoped deletion authority and current provider evidence before deleting the selected cluster.

## Behavior

The command SHALL bind its prompts and deletion authority to one cluster target. An affirmative answer to a default-negative prompt naming the exact target and warning about lost cluster state enables a second prompt. Only an exact case-sensitive name match authorizes deletion. `--yes` and `-y` are the explicit unattended authorization for the selected target and bypass both prompts.

| Prompt or provider result | Effect and disposition |
|---|---|
| First prompt declined, or either prompt cancelled or closed | Cancelled listing, exit 0 and zero destructive effects. |
| Typed name differs by any character or case | Failed listing naming the mismatch, nonzero exit and zero destructive effects. |
| Prompts required but no interactive input | Refusal with the explicit bypass option explained, nonzero exit and zero destructive effects. |
| Provider proves target absent | Informational listing and exit 0 without invoking delete. |
| Provider evidence is unavailable or changed | Typed failure with zero deletion calls. Require a fresh invocation to establish any new target authority. |
| Authoritative presence and valid confirmation | Use only kind's named cluster deletion on the bound provider. Report success after authoritative absence or report failure or unknown completion with the provider result. |

When preparing interactive confirmation, the controller SHALL capture a read-only observation for the selected target before the first prompt. When deletion is authorized, the controller SHALL revalidate the observed instance in the mutation scope immediately before dispatch. If a named cluster appears or is replaced between confirmation and action, then the controller SHALL refuse deletion. A disappeared instance resolves to the idempotent absent result.

The command SHALL retain host bind sources, configuration, credentials and neighboring clusters. It SHALL make zero Helm uninstall or independent Docker/prune calls. Top-level service `down` retains its separate workload route.

If cancellation happens while provider deletion is in flight, then the controller SHALL report the observed outcome or an unknown outcome and stop issuing effects. A later explicit invocation SHALL reacquire deletion authority for any remaining instance. Cancellation cannot restore deleted state.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-069-AC-1 | Decline, cancellation at either prompt and EOF during a prompt yield zero deletions and exit 0. A case mismatch or required input without a terminal yields zero deletions and a failed nonzero result. Both interactive prompts identify the literal target. | Test |
| FR-069-AC-2 | `--yes` and `-y` bypass both prompts. Confirmed deletion is scoped to the selected provider/name, makes exactly one kind deletion call, and preserves a neighboring cluster, host mount marker and unrelated kubeconfig entries. | Test |
| FR-069-AC-3 | A target absent from successful discovery can be torn down repeatedly with zero delete calls. Provider failure and a replaced target cause distinct failures and zero delete calls. | Test |
| FR-069-AC-4 | A provider-reported delete failure or interruption never reports confirmed deletion without evidence. Retry rereads provider state and uses fresh approval before a remaining instance can be deleted. | Test |
| FR-069-AC-5 | External interruption during discovery or while waiting at either prompt stops without further interaction or deletion. The process exits 130 and restores terminal mode after an active prompt. | Test |

## Dependencies

[The teardown requirement](./FR-006-cluster-down.md) already calls for nonzero on name mismatch, whereas `cluster-down.tsx` returns normally. The same legacy runner treats discovery exceptions as absence. Rust follows the specified mismatch exit and distinguishes failed discovery from proven absence.
