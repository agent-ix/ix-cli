---
id: FR-132
title: "Require declared module configuration and secrets"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-131"
    type: requires
---

# Require declared module configuration and secrets

## Description

When a selected command route declares required configuration or secrets, the
host shall confirm that each one is present before it starts the executable.

## Behavior

A module's configuration is a JSON object in
`modules/<storage namespace>.json` under the configuration directory of the
receipt's scope: the IX configuration root for a user receipt, and the
project's `.ix` directory for a project receipt. Each member name is a
declared configuration name. A required value is present if its JSON type
matches the declared `string`, `boolean`, `integer` or `float` kind. An
integer satisfies `float`. Undeclared members have no effect, so settings
remain usable after a rollback. A project receipt reads no user value.

If a required value is absent or has another type, then the host shall
refuse the launch with `capability_denied`. If the file is malformed, is not
a regular file or exceeds 1 MiB, then the host shall refuse with
`state_invalid`. A symbolic link is not a regular file. If the file cannot be
opened or read, then the host shall refuse with `storage_unavailable`.

The host shall ask the scope's secret store whether each required secret
exists under its qualified ID. That store is the scope's dedicated module
store under the [module storage identity](../../architecture/ADR-001-rust-ix-host.md#module-storage-identity).
[FR-182](../secrets/FR-182-module-secret-stores.md) defines the store.
A legacy or catalog credential satisfies no module requirement. This check
receives no secret value. If the store cannot answer, the host shall refuse the
launch with `storage_unavailable`. If a secret
is absent, or if the distribution has no secret store for modules, then the
host shall refuse the launch with `capability_denied`.

The check runs after authorization and inside the same receipt lease. A
refusal starts no child. A route without requirements reads no configuration
and asks no secret store.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-132-AC-1 | A route with a required value starts when each supported kind matches. An absent file, an absent member and a wrong type each refuse with `capability_denied` and zero child starts. | Test |
| FR-132-AC-2 | A route with a required secret refuses with `capability_denied` and zero child starts when the store lacks it or no store exists. It starts when the store reports the qualified ID in the receipt's scope. | Test |
| FR-132-AC-3 | A malformed file, an oversized file, a directory and a symbolic link in place of the configuration file each refuse with `state_invalid`. A route without requirements starts in each of these cases and makes no secret request. | Test |
| FR-132-AC-4 | A configuration file that cannot be opened and one that fails during reading each refuse with `storage_unavailable` and zero child starts. | Test |

## Dependencies

- [Module storage namespaces](../../architecture/ADR-001-rust-ix-host.md)
- [Declared credential resolution](../secrets/FR-078-resolve-declared-credentials.md)
