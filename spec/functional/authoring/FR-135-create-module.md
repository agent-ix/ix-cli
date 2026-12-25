---
id: FR-135
title: "Create a module directory"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/authoring/FR-136"
    type: requires
---

# Create a module directory

## Description

When an author requests a new module, IX shall create one directory that
already passes [candidate validation](./FR-136-validate-module-candidate.md).

## Behavior

`ix module new <publisher/name> [--kind command|server] [--output-dir <directory>]`
creates `<directory>/<name>`. The default kind is `command` and the default
directory is the working directory.

| Kind | Contents |
|---|---|
| `command` | A manifest with one passthrough route at the command root `<name>`, its executable `bin/run`, and an [`ix-module-test.toml`](./FR-137-run-module-fixtures.md) case for that route. |
| `server` | A manifest with one server named `<name>`, its start target `bin/server`, and an integer config declaration `port` that the server requires. |

The manifest is an encoding of the contract's manifest type. It declares
version `0.1.0`, the running host version as the minimum and no platform
restriction.

IX shall write and validate the contents in a staging directory beside the
destination, then publish them with one rename. If the destination exists,
then IX shall return `destination_exists`. If the identity or the resulting
module fails validation, then IX shall return that failure. No failure leaves
a destination or changes an existing one.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-135-AC-1 | A new command module and a new server module each pass `validate`, `test` and `package` without edits. | Test |
| FR-135-AC-2 | An occupied destination returns `destination_exists` and keeps its bytes. An unqualified or uppercase identity and a name that the host reserves as a command root each return `admission_rejected` with the contract's reason. The output directory stays empty after each of those refusals. | Test |

## Dependencies

- [Canonical module contract](ix://agent-ix/ix-module/FR-001)
