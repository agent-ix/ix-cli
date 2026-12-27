---
id: FR-115
title: "Request module lifecycle changes"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-062"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-086"
    type: requires
---

# Request module lifecycle changes

## Description

When an operator invokes a module lifecycle command, the Rust host shall
bind the requested action and its exact targets to one approved installation
scope before publishing state.

## Behavior

| Command | Requested action |
|---|---|
| `ix install` | Install and activate the exact closure of a module request or supplied scoped resolution lock. An explicit inactive selection publishes receipts only. |
| `ix link` | Install and activate a verified snapshot of an explicitly selected local directory. An explicit inactive selection publishes receipts only. |
| `ix uninstall` | Remove one or more exact receipt IDs from the selected scope, using the dependency checks in [publication](./FR-062-publish-module-activations.md). |
| `ix rollback` | Activate one or more explicitly selected retained receipt IDs under [rollback validation](./FR-062-publish-module-activations.md). |
| `ix modules lock` | Resolve one or more module requests together for the selected scope and write the resulting [lockfile](../catalog/FR-086-scoped-resolution-lockfiles.md) to a named path. |

The host shall reserve these command roots. User scope uses the selected
IX state root. An explicit project selection requires the current canonical
project and the operator's approval for that scope. An invocation with
`--no-project-config` cannot select a project scope.

If the operator supplies a lock, then the marketplace shall validate its
selected dependency edges and pins against the
[exact release requirements](./FR-117-admit-locked-contributions.md) before
publishing receipts.

The `ix modules lock` command shall use the resolver, catalogs and scope
selection of `ix install`. The command asks for no approval, because the lockfile
conveys none. The command shall leave receipts, activations, trust and grants
unchanged. `ix install --lock` installs the file after the ordinary approval. The
write replaces the named path in one step. If the path holds anything except a
valid lock for the same scope, then the host shall refuse the write and keep the
existing file. While the
[supported window](./FR-060-scoped-module-receipts.md#writes-during-the-supported-rollback-window)
refuses every catalog install, the command shall return `rollback_incompatible`
and write no file.

When approval is needed, the host shall present the action, canonical scope,
planned generation, and complete exact lock or receipt selection and its
effect on activation. A receipt selection identifies the module and version
of each retained receipt and the activation that the action ends, and marks a
receipt that is already absent. An approval authorizes that plan for the selected
action. An install lock supplied by a project, a general confirmation flag,
and a grant of artifact trust confer no install approval. A noninteractive
request without matching host-issued approval returns `approval_required`.
`--json` selects the form of the result. On a terminal the host still presents the
plan and asks for the approval on stderr, in the
[plain form of a machine result](../host/FR-048-terminal-rendering.md).
If the selected generation changes before publication, then the host shall
return `scope_changed` without accepting an approval for the stale plan.

The plan also marks each artifact that approval would newly trust under
[operator authority](./FR-133-manage-operator-authority.md). A supplied lock
is read from a file in the lock contract of the selected scope. A module
request is resolved from configured catalogs.

The help of `ix modules` shall name `quoin module`, which manages the
specification modules that Quoin and Quire read, because both commands are about
modules and neither manages the other's.

The commands shall report the committed phase using the host's result and
diagnostic contract. Durable receipt publication followed by a failed
activation identifies the installed receipts and the activation failure.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-115-AC-1 | The four built-in roots resolve to their lifecycle handlers. User selection binds the configured root, explicit project selection binds the canonical project, and project selection with `--no-project-config` performs zero lifecycle writes. | Test |
| FR-115-AC-2 | Inspect a proposed install that contains a dependency. Approval displays both exact artifacts and their digests and binds the action and scope. Declining, omitting approval in noninteractive mode, or reusing approval with a different action, dependency digest or scope produces no receipt publication. | Test |
| FR-115-AC-3 | Install from a matching approved lock, then request an inactive installation of a different version. The first reports the committed activation. The second reports the retained receipt and leaves the first activation selected. A failed activation after receipt commit reports that receipt as installed. | Test |
| FR-115-AC-4 | Undo or remove by exact receipt IDs selected from the same scope. An unknown or wrong-scope rollback receipt returns `receipt_missing`. An already removed receipt reports absence and writes no generation. | Test |
| FR-115-AC-5 | Request noninteractive removal of an active receipt, an inactive receipt and an already removed receipt. The presented plan names the scope and generation, the module and version of both retained receipts, the activation that ends and the absent receipt. The request returns `approval_required` and changes no state. | Test |
| FR-115-AC-6 | `ix modules --help` names `quoin module`. | Test |
| FR-115-AC-7 | Install a catalog module and link a directory with `--json` on a terminal, and answer the prompt. Approval publishes the change, and stdout is exactly the JSON report. Declining returns `approval_required` with empty stdout and changes no state. The same request without a terminal returns `approval_required` without a prompt. | Test |
| FR-115-AC-8 | Lock a module that has a dependency, twice from unchanged catalogs. Both files are byte-identical and name both exact artifacts, and no receipt or trust decision exists. A newer release appears. `ix install --lock` installs the locked versions after approval. Locking again replaces the file with the newer version. A path that holds other content or a lock of another scope keeps its bytes. | Test |
| FR-115-AC-9 | In the supported rollback window, `ix modules lock` returns `rollback_incompatible`, writes no file and creates no state root. | Test |

## Dependencies

- [Scoped module receipts](./FR-060-scoped-module-receipts.md)
- [Lifecycle publication and rollback](./FR-062-publish-module-activations.md)
- [Scoped resolution lockfiles](../catalog/FR-086-scoped-resolution-lockfiles.md)
