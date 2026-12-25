---
id: FR-182
title: "Store module secrets for each installation scope"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-081"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-132"
    type: references
---

## Description

The Rust host shall keep the secrets of each installed module in a store that is dedicated to the installation scope of its receipt.

## Behavior

- A module secret ID is `<storage namespace>.<name>`, where the namespace is the module's [storage identity](../../architecture/ADR-001-rust-ix-host.md#module-storage-identity) and therefore starts with `mod-`.
- The `ix-secrets` crate shall derive the storage address from the canonical user config root, the installation scope (user, or the project directory) and the qualified ID. A change to any of them yields a different entry. A legacy or catalog credential, an environment variable and an imported npm value satisfy no module address.
- The keyring backend shall use the dedicated service `ix-cli.module`. The age backend shall use a Rust-owned store at `rust-state/age/module` with its own identity. It follows the write authority of [FR-081](./FR-081-isolated-age-store.md): without the isolated selector it holds no module entry, and every write is refused.
- The backend mode and fallback rules of [FR-078](./FR-078-resolve-declared-credentials.md) apply. The launch check of [FR-132](../modules/FR-132-require-declared-module-inputs.md) asks for presence and receives no value.
- `ix secrets set <id>` and `ix secrets which <id>` shall accept a module secret ID only if an active module in the selected scope declares that name. `ix secrets rm <id>` shall accept any well-formed module secret ID, so that an operator can remove a value after the module is gone. `--project` selects the project scope. It is invalid for a legacy ID or a catalog reference.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-182-AC-1 | Changing the user root, the scope, the module namespace or the secret name yields a distinct storage address. A namespace that does not start with `mod-` or exceeds 64 characters is refused with `secret_id_invalid`. | Test |
| FR-182-AC-2 | Isolated age stores, reports and removes a module secret for one scope, and the other scope reports it unset. Shared selection reports it unset and refuses the write. Legacy and catalog stores keep their exact bytes. | Test |
| FR-182-AC-3 | A route with a required secret starts after the value is stored for the scope of its receipt. A value stored for another scope leaves it refused with `capability_denied`. | Test |
| FR-182-AC-4 | A module secret ID that no active module of the selected scope declares is refused with `secret_undeclared` before a prompt or backend access. `rm` of a well-formed module secret ID that has no entry reports it already absent. | Test |

## Dependencies

- [Module storage identity](../../architecture/ADR-001-rust-ix-host.md#module-storage-identity)
