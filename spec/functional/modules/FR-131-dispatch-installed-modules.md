---
id: FR-131
title: "Dispatch commands from installed receipts"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-130"
    type: requires
---

# Dispatch commands from installed receipts

## Description

When the host assembles its command registry, it shall derive every module
command from the active receipts of the user scope and the invocation's
project scope.

## Behavior

For each active receipt, the host shall admit the retained manifest from the
receipt's artifact for the current host and register each command root that
the receipt's activation binds. The registry orders receipts by scope and
module and starts no process.

Each registered root holds its exact contribution binding. At launch, the
host shall obtain a receipt lease for that binding, check the
[declared requirements](./FR-132-require-declared-module-inputs.md), and
start the executable inside the lease. The artifact pin stays held until the
child exits. At an operation request, the host shall obtain a lease for the
same binding and the exact [operation grant](./FR-130-persist-operator-authority.md)
and call the provider inside that lease.

| Lifecycle refusal | Dispatch denial |
|---|---|
| `trust_denied`, `module_inactive`, `activation_stale`, `artifact_mismatch`, `capability_denied`, `publication_uncertain`, `state_invalid`, `storage_unavailable` | The denial with the same code. |
| `receipt_missing` | `activation_stale` |
| Any other code | `state_invalid` |

If an active receipt is untrusted, damaged or incompatible, then the host
shall register its roots as ineligible with the matching denial and omit them
from root help and completion. If a selected scope or the authority record
cannot be read, then the host shall mark module dispatch unavailable with
that denial. Built-in commands remain usable in both cases.

An invocation without project configuration composes the user scope only.
Version output and built-in commands read no receipt.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-131-AC-1 | Install a fixture package with structured and passthrough commands, and run both through the assembled host from their receipts. Each child runs from the retained artifact and its exit code is preserved. | Test |
| FR-131-AC-2 | Compose a user module and a project module. Both roots dispatch inside the project. Outside it, and with project configuration disabled, only the user root dispatches. | Test |
| FR-131-AC-3 | A revoked, damaged or superseded receipt refuses its command with the matching denial and zero child starts, and is absent from root help. A second module and built-in commands stay usable. | Test |
| FR-131-AC-4 | A malformed scope record or authority record refuses module commands with `state_invalid`. Built-in commands succeed. | Test |

## Dependencies

- [Host module dispatch](../host/FR-049-compiled-module-dispatch.md)
- [Host dispatch implementation](https://linear.app/agent-ix/issue/AGE-2366)
