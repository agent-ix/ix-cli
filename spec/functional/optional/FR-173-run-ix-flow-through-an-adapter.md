---
id: FR-173
title: "Run ix-flow through an adapter module"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: specifies
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-170"
    type: requires
---

# Run ix-flow through an adapter module

## Description

When the operator runs `ix flow`, the `agent-ix/flow` module shall run the
`ix-flow` executable that the operator installed with the same native
arguments.

## Behavior

The module contains a manifest and an adapter executable. The module receipt
pins the adapter. The adapter contains no part of `ix-flow` and no workflow
runtime, and it never installs or updates anything.

The adapter takes the first executable file named `ix-flow` in the absolute
directories of `PATH`. It skips empty and relative entries, so the working
directory supplies no executable.

`ix-flow` receives every argument after `flow` unchanged, the working
directory, the standard streams and the adapter's environment. It replaces
the adapter process, so signals and the exit status belong to it. The module
supports Linux and macOS.

`ix flow --help` shows the module's static help and starts nothing. The host
reserves help only before the first argument, so `ix flow run --help` reaches
`ix-flow`.

If no executable is found, then the adapter exits Refused with
`provider_unavailable` and tells the operator to install `ix-flow`. If the
executable cannot start, then the adapter exits Internal with
`provider_failed`.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-173-AC-1 | Through the installed module, a fixture `ix-flow` receives the exact arguments, including empty, option-like and non-UTF-8 ones, and the working directory and standard input of the invocation. | Test |
| FR-173-AC-2 | The fixture's permitted exit status and terminating signal become the host's status. The reserved command-not-found status ends Internal under [FR-049](../host/FR-049-host-dispatch-lifecycle.md). | Test |
| FR-173-AC-3 | Root help and `ix flow --help` show the module's static help and start nothing. `ix flow run --help` reaches the fixture. | Test |
| FR-173-AC-4 | Without `ix-flow`, and with one only in the working directory or without execute permission, the adapter refuses with `provider_unavailable`. No file is created. An executable that cannot start returns `provider_failed`. | Test |

## Dependencies

- [Passthrough lifecycle](../../architecture/ADR-001-rust-ix-host.md#child-lifecycle)
