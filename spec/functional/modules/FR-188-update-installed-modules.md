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
- A `behind` module has a newer version that the resolver selects for this platform from the source it was installed from, together with the other active modules and pins. A member whose active bundle requires its installed version is therefore `current` until a newer bundle allows more. If the active modules have no common selection, then each module is judged alone, and the update reports the conflict.
- `ix modules --outdated` shall list each `behind` module with its installed and available versions, and each `pinned` module as pinned. It shall change no module state.
- If the catalog states that the available version, or a module that this version needs, requires another version of `ix`, then `ix modules --outdated` shall say that the version needs a newer `ix` and name `ix update`. The JSON row carries the unmet requirement as `needs_host`. The host reads this from the catalog alone and downloads no package. A release without a stated requirement has no such note, and the update still decides from the manifest.
- `ix modules pin <publisher/name>` shall keep a module at its installed version in the selected scope. `ix modules unpin <publisher/name>` shall remove that mark.
- `ix update --modules` shall update every `behind` module. `ix update <publisher/name>` shall update that module. `ix update` without either keeps the meaning of [FR-140](../host/FR-140-update-through-owner.md).
- The host shall resolve the whole update as one lock, so that a bundle and its members move together, with each pinned module held at its installed artifact. A pinned module that its source does not list, such as a linked module or a withdrawn version, stays as it is and does not take part in the resolution. The same applies to an `unlisted` module, and to a listed module that stays in place but whose installed version its source withdrew.
- Each installed module that needs a module outside the resolution, directly or through other modules, shall keep its installed version, also outside the resolution. The same applies to each module that one of these needs.
- The host shall report no module that stays for this reason as `behind`. The other modules update.
- Before any change the host shall present every module that moves, from which version to which, and every pinned module, and ask once.
- The update publishes one activation generation. A refused, failed or interrupted update leaves the earlier active set.
- After an update the host shall print the `ix rollback` command that selects the earlier receipts, with `--project` when the update changed the project scope. The operator repeats global options such as `--config-root`.
- If a newer version needs a newer `ix`, then the host shall hold that module, and each module whose newer version needs it, at the installed version. It shall update the other modules, name each held module and its refused version, and say to run `ix update`. When the operator named that module, the host shall refuse with the same reason and install nothing.
- The host shall ask again only when the update without the held modules contains an artifact that the operator did not approve.
- If admission refuses a newer version for another reason, then the host shall report that reason and install nothing.
- The host shall read the standings from the sources that search and install read, with the official catalog of [FR-186](../catalog/FR-186-official-catalog.md).
- The host shall hold one lock from the read to the write of the pins, so that two pin commands both take effect.
- After an eligible command, the notice of [FR-142](../host/FR-142-cached-update-notices.md) shall also report modules with newer versions in the cached catalog. It follows the same settings and silence, and contacts no source.
- The host shall update no module without this request. `update.autoInstall` does not cover modules.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-188-AC-1 | Each active module gets one standing, and `ix modules --outdated` names each `behind` module with both versions and changes no state. Of two `behind` modules it marks only the one whose version, or a version that it needs, requires a newer host, in text and in JSON, with no package read. | Test |
| FR-188-AC-2 | Two modules and a bundle update after one approval in one generation, and the printed `ix rollback` command restores the earlier versions, in the user scope and in the project scope. | Test |
| FR-188-AC-3 | A declined approval or a missing artifact leaves the earlier active set. | Test |
| FR-188-AC-4 | A pinned module keeps its version through `ix update --modules` and is listed as pinned. A pinned module that no source lists does not stop the update of the others, also when another installed module needs it. The modules that need it, and the modules that those need, keep their versions and receipts. | Test |
| FR-188-AC-5 | Of two `behind` modules, one needs a newer host. The other one is updated after one approval, the held one keeps its version, and the report names it and `ix update`. A request for only the held module is refused and changes nothing. | Test |
| FR-188-AC-6 | The module notice appears only when automatic checks are active and the cached catalog has a newer version, and it causes zero source calls. | Test |
| FR-188-AC-7 | Two concurrent pin commands for different modules leave both pins. | Test |
| FR-188-AC-8 | A member with a newer version than its active bundle allows is not `behind`, and no notice counts it. With a newer bundle that allows it, both are `behind` and move together. | Test |

## Dependencies

- [Resolve marketplace dependencies](../catalog/FR-085-resolve-marketplace-dependencies.md)
- [Publish module activations](./FR-062-publish-module-activations.md)
