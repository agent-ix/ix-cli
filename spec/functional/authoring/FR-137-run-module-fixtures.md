---
id: FR-137
title: "Run module fixture cases"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/authoring/FR-136"
    type: requires
---

# Run module fixture cases

## Description

When an author tests a module, IX shall validate one captured copy
and run its declared cases from that copy through the host's module execution
path.

## Behavior

`ix module test [<path>]` accepts a module directory or package file and reads the optional UTF-8 file
`ix-module-test.toml`, of at most 256 KiB, at the root of the captured copy.
The default is the working directory. The file holds a list of `cases`.

| Field | Value |
|---|---|
| `name` | Nonempty single-line text, unique in the file. |
| `command` | The command root followed by the route path. |
| `arguments` | Arguments after the route path. Defaults to none. |
| `timeout_seconds` | Time limit from 1 to 600. Defaults to 30. |
| `expect` | `{ exit = <status> }` for a passthrough route, or `{ report = "ok" }` with any status of the [structured protocol](ix://agent-ix/ix-module/FR-002) for a structured route. |

IX shall check every case before it starts the first child. An unknown field,
repeated name, undeclared route, argument that the
[host refuses for that route](../host/FR-049-host-dispatch-lifecycle.md), or
expectation of the wrong mode returns `fixture_invalid`. A declared command
route without a case returns `fixture_missing`.

Cases run one at a time in file order under the host's process supervision and
environment allowlist. `IX_CONFIG_ROOT` names an empty scratch directory. Every
mediated operation is denied with `capability_denied`, so a case reads no
credential. A passthrough child inherits the caller's streams and runs in its own
process group, so a case cannot depend on terminal input. IX repeats a
structured child's stderr as diagnostics. When a case's child exits, IX terminates
every process that remains in the case's process group before it continues.

The run ends at the first case whose status differs, whose exchange fails or
whose time limit passes, and returns `fixture_failed` with the case as the
subject. A limit terminates the child's process tree first. A signal to IX
during a case ends the run and returns `operation_cancelled` with the
[shell status](../host/FR-049-host-dispatch-lifecycle.md) of that signal.

A server start target is an explicit operator action. IX reports declared
servers and never starts them. A module without command routes passes after
validation.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-137-AC-1 | Structured and passthrough cases with matching expectations pass, including an expected refusal and an expected nonzero exit. A module with only a server passes and its start target never runs. | Test |
| FR-137-AC-2 | An unknown field, a repeated name, an undeclared route, an undeclared structured argument and a mode mismatch return `fixture_invalid`. An uncovered route returns `fixture_missing`. Each occurs with zero child starts, including when an earlier case is valid. | Test |
| FR-137-AC-3 | A different status, a protocol violation and an expired time limit each return `fixture_failed` with the case name. After the limit the child no longer runs and later cases do not start. A termination signal during a passthrough case returns `operation_cancelled` with status 143 even when the child exits as expected. | Test |
| FR-137-AC-4 | A child sees an empty configuration root other than the caller's. A mediated operation receives `capability_denied`. | Test |
| FR-137-AC-5 | A background process that a passing or a failing passthrough case leaves behind no longer runs when the next case starts or the command returns. | Test |

## Dependencies

- [Module dispatch and supervision](../host/FR-049-host-dispatch-lifecycle.md)
- [Structured executable protocol](ix://agent-ix/ix-module/FR-002)
