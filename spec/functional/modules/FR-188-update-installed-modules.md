---
id: FR-188
title: "Update installed modules"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-085"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-062"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-115"
    type: requires
---

# Update installed modules

## Description

When the operator asks, the host shall report the installed modules that have a
newer catalog version and move them forward in one approved activation.

## Behavior

- Every active module has exactly one standing: `current`, `behind`, `pinned` or `unlisted`. A pinned module is `pinned` whatever the catalog offers. A module that its installed source does not list for this platform, such as a linked module, is `unlisted`.
- A `behind` module has a newer version that the resolver selects for this platform from the source it was installed from.
- `ix modules --outdated` shall list each `behind` module with its installed and available versions, and each `pinned` module as pinned. It shall change no module state.
- `ix modules pin <publisher/name>` shall keep a module at its installed version in the selected scope. `ix modules unpin <publisher/name>` shall remove that mark.
- `ix update --modules` shall update every `behind` module. `ix update <publisher/name>` shall update that module. `ix update` without either keeps the meaning of [FR-140](../host/FR-140-update-through-owner.md).
- The host shall resolve the whole update as one lock, so that a bundle and its members move together, with each pinned module held at its installed artifact.
- Before any change the host shall present every module that moves, from which version to which, and every pinned module, and ask once.
- The update publishes one activation generation. A refused, failed or interrupted update leaves the earlier active set.
- After an update the host shall print the `ix rollback` command that selects the earlier receipts.
- If admission refuses a newer version, for example because it needs a newer `ix`, then the host shall report that reason and install nothing.
- After an eligible command, the notice of [FR-142](../host/FR-142-cached-update-notices.md) shall also report modules with newer versions in the cached catalog. It follows the same settings and silence, and contacts no source.
- The host shall update no module without this request. `update.autoInstall` does not cover modules.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-188-AC-1 | Each active module gets one standing, and `ix modules --outdated` names each `behind` module with both versions and changes no state. | Test |
| FR-188-AC-2 | Two modules and a bundle update after one approval in one generation, and the printed `ix rollback` command restores the earlier versions. | Test |
| FR-188-AC-3 | A declined approval or a missing artifact leaves the earlier active set. | Test |
| FR-188-AC-4 | A pinned module keeps its version through `ix update --modules` and is listed as pinned. | Test |
| FR-188-AC-5 | A newer version whose manifest needs a newer host reports that reason and is not installed. | Test |
| FR-188-AC-6 | The module notice appears only when automatic checks are active and the cached catalog has a newer version, and it causes zero source calls. | Test |

## Dependencies

- [Resolve marketplace dependencies](../catalog/FR-085-resolve-marketplace-dependencies.md)
- [Publish module activations](./FR-062-publish-module-activations.md)
