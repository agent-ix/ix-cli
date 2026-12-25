---
id: FR-200
title: "Reserve Agent IX tool roots for their first-party modules"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-170"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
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

A module from a private source gets its assignment in the same table. A module
that claims an assigned root declares one passthrough route at the root path.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-200-AC-1 | A module with another identity that declares an assigned root fails validation and installation with the reserved-route cause and no receipt. | Test |
| FR-200-AC-2 | Without its module, each assigned root exits Refused with `provider_unavailable` and names the install command. Root help omits it. | Test |
| FR-200-AC-3 | Each assigned module installs and receives the native arguments after its root unchanged, and its exit status becomes the host's status. | Test |

## Dependencies

- [Module manifest contract](ix://agent-ix/ix-module/FR-001)
