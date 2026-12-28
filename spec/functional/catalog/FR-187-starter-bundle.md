---
id: FR-187
title: "Set up the starter bundle with one approval"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-186"
    type: requires
---

# Set up the starter bundle with one approval

## Description

The host shall install the starter set through the ordinary bundle and module
install contracts.

## Behavior

`agent-ix/starter` is an ordinary bundle module in the official catalog. Its
manifest names the commands of the `flow`, `quire` and `quoin` modules, and its
catalog release requires each module at the exact version that was tested with the
others. The `agent-plugins` repository owns the manifest, in `modules/starter`, beside
the catalog that pins the versions. The packages of version `<version>` are in the
GitHub release `starter-v<version>` of that repository. The host has no starter-specific code path. The standard
download carries the bundle and module archives as the
[bundled catalog](./FR-186-official-catalog.md), so setup works offline. Setup is
`ix install agent-ix/starter`, with or without `--offline`. The
small download carries `ix` alone and `ix install agent-ix/starter` completes it.

Setup shows the install plan and asks once. The setting
`IX_APPROVED_RELEASE=<publisher>/<name>@<version>` names one exact release for an
unattended machine. It approves the plan of `ix install` only if every artifact comes
from the bundled catalog of this distribution, under the conditions of
[FR-060](../modules/FR-060-scoped-module-receipts.md). The offline setup from the
standard download therefore needs no terminal. An online setup needs none either while
the network catalog selects the same artifacts. The setting approves no other version
and no artifact that the bundled catalog lacks. It only approves a first installation,
and an install that changes nothing because the set is already active. It never replaces
or downgrades a module, never adds a removed member to a set of which other modules
remain, and never trusts a module again that was installed and then revoked. After the
whole set is removed, it approves a new first installation. Without a terminal, such a request is refused and changes nothing. `ix link` ignores the setting, and a lock that contains linked content
still needs an approval, because a directory can claim any name and version. A
malformed value is refused when an install reads the setting.

### Specification modules

Quire validates against specification modules, which hold the document types and
their schemas. They are data and no `ix` modules. A `quire` that finds none starts
`quoin module ensure-defaults` with the `quoin` on `PATH`, which installs the default
ones from the network. The set has its `quoin` only behind `ix quoin`, and a machine
can be offline. The standard download therefore carries, in
`ix-catalog/spec-modules`, the default specification modules of the Quoin in the set,
one directory for each. The host never copies them to the configuration of Quoin.
The small download carries none.

Quire has no specification module of the operator when both of these hold:

- `IX_FILAMENT_MODULES_PATH` and `IX_SCHEMA_PATH` are unset or empty.
- No specification module is installed in `filament/modules` of the config root that
  Quire uses.

Quoin installs specification modules in the config root of the invocation, from
`--config-root` or `IX_CONFIG_ROOT`. Without one it uses `IX_HOME`, or else `~/.ix`. Quire
reads only `IX_HOME` and `~/.ix`. If the invocation has a config root, then the host shall
therefore set `IX_HOME` of `agent-ix/quire` to it, so that both use the same modules.

When the host starts the program of `agent-ix/quire` in that state, it shall supply
one of these:

- If the distribution carries specification modules, then the host sets
  `IX_FILAMENT_MODULES_PATH` to their directory.
- If it carries none and `agent-ix/quoin` is active, then the host puts the directory
  of that module's program first in `PATH`. It checks the receipt of Quoin as for a
  start of `ix quoin` and holds the artifact until Quire exits. If the check fails or
  the release of Quoin is blocked, then `PATH` stays unchanged.

The modules of the operator therefore always win, and after the first installation
Quire reads the installed ones. The host does neither for another module, or for an
`agent-ix/quire` that receives no variables under
[FR-201](../optional/FR-201-tool-module-environment.md). `IX_OFFICIAL_CATALOG` does
not change this rule, because no catalog is read.

### Update, rollback and removal

The set updates and rolls back as one through its receipts.

A bundle stands for its exact set. When the operator removes a member, the plan
of `ix uninstall` therefore also lists and removes the bundle receipts that need
it. This applies to every module that contributes only bundles. The other members
stay active as separate modules, and each update moves them separately. The
removed module stays removed: no update adds it back while nothing installed
needs it. Installing the bundle again restores the set. If a module with other
contributions needs the member, then the removal is refused with
`dependency_in_use` as before.

When `quoin` or
`quire` is already on `PATH` outside `ix`, setup says so and leaves that
installation unchanged. Local commands, elements, config and secrets stay built
in.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-187-AC-1 | With bundled archives and no network, setup leaves `ix quoin --version`, `ix quire --version` and `ix flow --version` answering. | Test |
| FR-187-AC-2 | Without a terminal and a network, an install of the bundled starter set succeeds when the setting names its exact version. It is refused and changes no state when the setting names another version or module, when an artifact of the plan is not in the bundled catalog with the planned digest, or when the plan replaces an installed module. An online install succeeds in the same way if the network catalog selects the bundled artifacts or cannot be reached, and is refused if it selects others. Malformed values are refused. A linked directory with the same name and version still needs an approval. | Test |
| FR-187-AC-3 | One `ix uninstall` of a member removes it with the bundle and leaves the other members active. A later update does not restore it. Set update and rollback act on all members together. | Test |
| FR-187-AC-4 | A standalone `quoin` or `quire` is reported and left unchanged. | Test |
| FR-187-AC-5 | After an offline setup from the standard download, with no `quoin` on `PATH` and no specification module installed, `ix quire validate` of a valid requirement exits 0 and installs no specification module. The program of `agent-ix/quire` receives the carried directory in `IX_FILAMENT_MODULES_PATH`. It receives the operator's value when `IX_FILAMENT_MODULES_PATH` or `IX_SCHEMA_PATH` is set, and no value when a specification module is installed or the distribution carries none. Another module never receives the carried directory. | Test |
| FR-187-AC-6 | After a setup from a distribution without specification modules, with none installed, `ix quire validate` finds the `quoin` of the set before another one on `PATH`, installs the default specification modules with it and exits 0. The next run uses the installed ones. Without an active `agent-ix/quoin`, or for another module, `PATH` stays unchanged. | Test |
| FR-187-AC-7 | With `--config-root` or `IX_CONFIG_ROOT`, `ix quire` finds the specification modules that `ix quoin`, or the Quoin that it starts, installed there, also when `IX_HOME` names another directory. Without them it uses `IX_HOME`, or else `~/.ix`. | Test |

## Dependencies

- [FR-186](./FR-186-official-catalog.md) supplies the catalog that lists the bundle.
- [FR-201](../optional/FR-201-tool-module-environment.md) lists the variables of the Quire module.
- [FR-060](../modules/FR-060-scoped-module-receipts.md) sets what an approval of a catalog plan covers.
