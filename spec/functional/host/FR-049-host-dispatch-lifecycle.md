---
type: FR
object: state_machine
id: FR-049
title: "Rust IX host dispatch lifecycle"
relationships:
  - target: "ix://agent-ix/ix-cli/FR-047"
    type: specifies
---

# Rust IX host dispatch lifecycle

## Description

The Rust IX host shall advance each command-line invocation from parsing to one terminal outcome. The invocation carries a typed operation after route selection. Native aliases resolve to the same canonical route as their target. Optional executable routes require a selected provider from the active installation set.

## Inputs

- Native arguments retain OS string boundaries until a selected operation requires a typed value.
- A selected operation is help, version, completion for a supported shell, update in check or install mode, a canonical built-in route, or an optional provider invocation.
- An optional provider invocation carries a reserved route identity, the remaining native arguments, and any explicit configuration root. The active installation supplies the absolute executable path.

## Outputs

- The process status is a kit outcome, the reserved command-not-found status, or a permitted executable status.
- A host diagnostic carries a stable error code and a display message. Process failures identify the spawn or wait phase.

## Operations

### parse

Resolve host flags, select the route, and validate the arguments before requesting a provider. An unknown route terminates with `command_not_found`. Malformed arguments for a known route terminate with `invalid_invocation`.

### resolve

Look up the provider required by the selected route. Missing providers return `provider_unavailable`. An unusable entrypoint returns `provider_failed` before spawn.

### render

Write an offline result to stdout. A write failure returns `output_failed` with the kit Internal outcome.

### start

Launch the selected executable with the remaining native arguments, inherited streams, invocation working directory, and explicit environment. A launch failure returns `provider_failed`.

### finish

Wait for the direct child. Preserve its permitted exit code or the Unix shell exit status for signal termination. A wait failure or unsupported child status returns `provider_failed` with the kit Internal outcome.

## States

| State | Description |
|---|---|
| Received | The host has the native invocation arguments. |
| OfflineReady | A display or host-owned operation can run without a provider. |
| AwaitingProvider | The host has selected a route that requires a provider. |
| ExecutableReady | The resolver supplied an absolute entrypoint for the selected executable route. |
| Running | The host started the selected child and owns its wait. |
| Completed | Terminal. The host wrote a result or observed a permitted child status. |
| Unknown | Terminal. Command lookup returned the reserved command-not-found status. |
| Invalid | Terminal. Argument validation returned the kit Invalid outcome. |
| Refused | Terminal. Provider resolution returned the kit Refused outcome. |
| Failed | Terminal. The host returned the kit Internal outcome for an execution or output failure. |

## Transitions

| From | To | Trigger | Guard | Emits |
|---|---|---|---|---|
| Received | OfflineReady | parse | | |
| Received | AwaitingProvider | parse | | |
| Received | Unknown | parse | | |
| Received | Invalid | parse | | |
| AwaitingProvider | ExecutableReady | resolve | | |
| AwaitingProvider | Refused | resolve | | |
| AwaitingProvider | Failed | resolve | | |
| OfflineReady | Completed | render | | |
| OfflineReady | Failed | render | | |
| ExecutableReady | Running | start | | |
| ExecutableReady | Failed | start | | |
| Running | Completed | finish | | |
| Running | Failed | finish | | |

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-049-AC-1 | Help, version, and completion produce a result with zero provider lookups. | Test |
| FR-049-AC-2 | An unknown route exits with `command_not_found`; malformed known-route arguments exit Invalid. Both terminate before provider lookup. | Test |
| FR-049-AC-3 | When a reserved route has no active provider, the resolver is queried for that route once and the host terminates Refused with activation guidance. | Test |
| FR-049-AC-4 | When a selected provider has a relative path or an absolute path that fails to spawn, the host terminates Internal with `provider_failed`. | Test |
| FR-049-AC-5 | An available executable receives native arguments. A permitted exit status or Unix signal status becomes the invocation's status. A child exit with the reserved command-not-found status terminates Internal. | Test |
| FR-049-AC-6 | A failed write of an offline result terminates Internal with `output_failed`. | Test |

## Dependencies

- [Rust IX host contract](./FR-047-rust-host-contract.md)
- [Rust IX host and module boundaries](../../architecture/ADR-001-rust-ix-host.md)
