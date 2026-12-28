---
id: FR-133
title: "Manage module trust and operation grants"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-115"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-130"
    type: requires
---

# Manage module trust and operation grants

## Description

The host shall change module trust and operation grants only through an
operator's approval of the exact change.

## Behavior

| Command | Effect |
|---|---|
| `ix install`, `ix link` | The plan marks each artifact that has no current trust decision. Approval records trust for exactly those artifacts in the planned scope before installation starts. |
| `ix modules authority` | List trust decisions and grants with their bindings. |
| `ix modules grant` | Grant one operation to one command path of an active module in the selected scope. The request names the operation, its version, the service audience and an optional declared secret. |
| `ix modules revoke` | Revoke every trust decision that matches one source, publisher or artifact digest, or one grant ID. |
| `ix modules repair` | Restore a missing [authority lock](./FR-130-persist-operator-authority.md) of the state root and [recover the selected scope](./FR-063-recover-module-publication.md). |

The host shall present each grant or revocation with its complete binding
and ask for approval. If approval is declined or no terminal is available,
then the host shall return `approval_required` and change nothing.
`ix rollback` records no trust.

If a grant names an inactive module, an undeclared command path or an
undeclared secret, then the host shall refuse it and change nothing. A
revocation that matches nothing reports zero removals and changes nothing.

Repair changes no decision and needs no approval. The host shall attempt both
recoveries when one of them fails, and report a restored authority lock. A
refusal caused by a missing authority lock shall name `ix modules repair` as
its remedy.

When an operator runs `ix install`, `ix link` or `ix modules lock`, or an online
`ix update --modules` or `ix modules --outdated`, the host shall check the
stored module state before it reads a catalog. If that state is damaged, then the host
shall refuse the command with the cause, and not with a catalog error.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-133-AC-1 | An approved install records trust for each planned artifact in the planned scope. A declined install, and a noninteractive one without a matching [approval in advance](./FR-060-scoped-module-receipts.md), record nothing. A second install of the same lock keeps the recorded IDs. | Test |
| FR-133-AC-2 | An approved grant appears in the listing with its exact binding and authorizes the command's next operation. Revoking its ID denies the following operation and keeps the module's trust. | Test |
| FR-133-AC-3 | A grant for an inactive module, an undeclared command path or an undeclared secret changes nothing. | Test |
| FR-133-AC-4 | Noninteractive grant and revocation requests present the change, return `approval_required` and preserve the record. | Test |
| FR-133-AC-5 | An approved revocation by source, by publisher and by artifact digest each withdraws the matching trust. The module's next command returns `trust_denied`. A module from another source and publisher keeps its trust and starts. | Test |
| FR-133-AC-6 | Without the authority lock file, the listing and a revocation return `state_invalid` with reason `authority_lock_missing` and a remedy that names `ix modules repair`. Repair reports the restored lock, also when recovery of the selected scope fails. The next approved revocation withdraws the trust. A module command refused with `state_invalid` names the same remedy. An install, a link, a lock, an online update and an online outdated listing return the same refusal and write no lockfile. Beside an invalid authority record they return `state_invalid` too. Repair beside an invalid authority record returns `state_invalid`. | Test |

## Dependencies

- [Lifecycle approval](./FR-115-module-lifecycle-commands.md)
- [Module installation and rollback implementation](https://linear.app/agent-ix/issue/AGE-2346)
