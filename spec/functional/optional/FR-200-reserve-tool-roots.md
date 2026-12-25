---
id: FR-200
title: "Reserve Agent IX tool roots for their first-party modules"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-170"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-202"
    type: requires
---

# Reserve Agent IX tool roots for their first-party modules

## Description

The host shall admit each Agent IX tool root only from the first-party module
that the host assigns to it.

## Behavior

This extends the assignment table of
[FR-170](./FR-170-reserve-optional-roots.md). Planned in AGE-2378 and AGE-2379.

| Root | Assigned module | Program run by the module |
|---|---|---|
| `quoin`, `quire` | `agent-ix/quoin`, `agent-ix/quire` | the tool of the same name |
| `assurance` | `agent-ix/assurance` | `engineering-assurance` |
| `signet` | `agent-ix/signet` | `signet` |
| `fsl` | `agent-ix/fsl` | `fsl` |
| `board` | `agent-ix/board` | `ix-board` |
| `relay` | `agent-ix/relay` | `agent-msg` |

A module that claims an assigned root declares one passthrough route at the
root path. It comes from a first-party source as defined by
[FR-202](../catalog/FR-202-listing-provenance.md), or from a local directory
that the operator links explicitly.

### Assignments from a private source

The table above lists public modules only. The assignment of a private module is
data in the index of a first-party private source, and no public file or host
output names it.

- The index can carry `assignments`, a list of `{ root, module, environment }`.
  `module` is an `agent-ix` module that the index lists. `environment` names the
  additional variables of [FR-201](./FR-201-tool-module-environment.md).
- The host reads assignments from the last validated index of a registered
  source, also offline. An index of any other source that carries the field is
  refused with `catalog_index_invalid`.
- An assignment for a built-in root, a root in the table or a root of FR-170
  makes the index invalid.
- Without the registered source, the root is an unknown command.
- If another active module already holds the root, that module keeps running.
  Installation of the assigned module returns `activation_rejected` with cause
  `route_conflict` and names the other module. The host uninstalls nothing.
- Removing the source ends the assignment for new installations. An installed
  module keeps its root and variables.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-200-AC-1 | A module with another identity that declares an assigned root fails validation and installation with the reserved-route cause and no receipt. | Test |
| FR-200-AC-2 | Without its module, each root in the table exits Refused with `provider_unavailable` and names the install command. Root help omits it. | Test |
| FR-200-AC-3 | Each assigned module installs and receives the native arguments after its root unchanged, and its exit status becomes the host's status. | Test |
| FR-200-AC-4 | With a first-party private source fixture registered, its assigned module installs and runs at its root, online and from the cached index, and another module that declares the root is refused. Without the source, the root returns `command_not_found`, and help, completion and diagnostics do not name the module. | Test |
| FR-200-AC-5 | The official index, and the index of any operator source outside the distribution's list of Agent IX endpoints, are each refused when they carry `assignments`. So is a private assignment for a built-in root, an FR-170 root or a root in the table. | Test |
| FR-200-AC-6 | When an active module already holds a privately assigned root, it still runs, and installation of the assigned module returns `activation_rejected` with cause `route_conflict` and activates nothing. | Test |

## Dependencies

- [Module manifest contract](ix://agent-ix/ix-module/FR-001)
- [Catalog sources](../catalog/FR-072-catalog-sources.md)
