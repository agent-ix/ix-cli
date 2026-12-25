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

If an active receipt is untrusted, damaged or incompatible, then
the host shall register its roots as ineligible with the matching denial.
The host shall omit ineligible roots from root help and completion.

If any selected scope or the authority record cannot be read, then
the host shall refuse every module command with the matching denial, including
a command from another selected scope that is readable. The unreadable scope
could own a conflicting root. Built-in commands remain usable in both cases.

The host shall select scopes from the configuration root and project option
that its command-line parser accepts. A configuration root need not be valid
UTF-8. Arguments after a module root belong to the module.

An invocation without project configuration composes the user scope only.
Only help, shell completion and a command root outside the built-in tree
compose the module registry. Version output and every other built-in command
run without composing it.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-131-AC-1 | Install a fixture package with structured and passthrough commands, and run both through the assembled host from their receipts. Each child runs from the retained artifact and its exit code is preserved. | Test |
| FR-131-AC-2 | Compose a user module and a project module. Both roots dispatch inside the project. Outside it, and with project configuration disabled, only the user root dispatches. | Test |
| FR-131-AC-3 | A revoked, damaged or superseded receipt refuses its command with the matching denial and zero child starts, and is absent from root help. A second module and built-in commands stay usable. | Test |
| FR-131-AC-4 | Install one module in the user scope and one in a project scope. A malformed record in either scope, or a malformed authority record, refuses both modules' commands with `state_invalid` and zero child starts. Built-in commands succeed. | Test |
| FR-131-AC-5 | Both spellings of the configuration root option select the root that the command-line parser accepts, including a root that is not valid UTF-8. The same options after a module root select nothing. | Test |

## Dependencies

- [Host module dispatch](../host/FR-049-compiled-module-dispatch.md)
- [Host dispatch implementation](https://linear.app/agent-ix/issue/AGE-2366)
