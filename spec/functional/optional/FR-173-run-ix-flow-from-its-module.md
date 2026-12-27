---
id: FR-173
title: "Run ix-flow from its module"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: specifies
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-170"
    type: requires
---

# Run ix-flow from its module

## Description

When the operator runs `ix flow`, the host shall run the `ix-flow` program that
the installed `agent-ix/flow` module contains, with the same native arguments.

## Behavior

The `agent-ix/flow` package contains a manifest and the native `ix-flow`
program for its platform. The `ix-flow` repository builds and releases it. The
module receipt pins the program. After the installation `ix flow` needs no
separate `ix-flow` and no network.

The host starts only the program of the module. An `ix-flow` on `PATH` or in the
working directory is another installation. The host never starts, changes or
updates it.

`ix-flow` receives every argument after `flow` unchanged, the working directory,
the standard streams and the variables of
[FR-201](./FR-201-tool-module-environment.md).

`ix flow --help` shows the module's static help and starts nothing. The host
reserves help only before the first argument, so `ix flow run --help` reaches
`ix-flow`.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-173-AC-1 | Through the installed module, a fixture `ix-flow` receives the exact arguments, including empty, option-like and non-UTF-8 ones, and the working directory and standard input of the invocation. | Test |
| FR-173-AC-2 | The fixture's permitted exit status and terminating signal become the host's status. The reserved command-not-found status ends Internal under [FR-049](../host/FR-049-host-dispatch-lifecycle.md). | Test |
| FR-173-AC-3 | Root help and `ix flow --help` show the module's static help and start nothing. `ix flow run --help` reaches the fixture. | Test |
| FR-173-AC-4 | With no `ix-flow` on `PATH`, `ix flow` runs the module's program. With another executable `ix-flow` on `PATH` and in the working directory, it still runs the module's program. The host creates no file in either case. | Test |

## Dependencies

- [Passthrough lifecycle](../../architecture/ADR-001-rust-ix-host.md#child-lifecycle)
- [Variables of tool modules](./FR-201-tool-module-environment.md)
