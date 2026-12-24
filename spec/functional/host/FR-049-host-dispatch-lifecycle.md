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
- A selected operation is help, version, completion for a supported shell, update in check or install mode, a built-in invocation, or an optional provider invocation.
- A built-in invocation carries its canonical route and validated arguments. Alias selection preserves the target's argument values and global settings.
- An optional provider invocation carries a reserved route identity, the remaining native arguments, and any explicit configuration root. The active installation supplies the absolute executable path.

## Outputs

- The process status is a kit outcome, the reserved command-not-found status, or a permitted executable status.
- A host diagnostic carries a stable error code and a display message. Process failures identify the spawn or wait phase.

## Operations

### parse

Resolve the host flags and identify the route. When a route uses a host-owned argument schema, the host shall validate against that schema before selecting the operation. An unknown route terminates with `command_not_found`. Malformed host-owned arguments terminate with `invalid_invocation`.

An optional reservation carries the remaining arguments as opaque native arguments. Provider resolution decides whether the reservation is available. When an active route has admitted static argument metadata, the host shall apply its declared validation before launching the executable. Passthrough arguments outside that metadata remain opaque.

### bind_builtin

Resolve the canonical invocation to its built-in handler. When that handler is unavailable in the bootstrap distribution, the host shall terminate Refused with `provider_unavailable`.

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
| BuiltinReady | A validated built-in invocation carries a canonical route and argument values. |
| AwaitingProvider | The host has selected a route that requires a provider. |
| ExecutableReady | The resolver supplied an absolute entrypoint for the selected executable route. |
| Running | The host started the selected child and owns its wait. |
| Completed | Terminal. The host wrote a result or observed a permitted child status. |
| Unknown | Terminal. Command lookup returned the reserved command-not-found status. |
| Invalid | Terminal. Argument validation returned the kit Invalid outcome. |
| Refused | Terminal. A required provider or built-in handler was unavailable. |
| Failed | Terminal. The host returned the kit Internal outcome for an execution or output failure. |

## Transitions

| From | To | Trigger | Guard | Emits |
|---|---|---|---|---|
| Received | OfflineReady | parse | Valid host-owned offline operation | |
| Received | BuiltinReady | parse | Valid built-in invocation | |
| Received | AwaitingProvider | parse | Valid host flags followed by a reserved executable route | |
| Received | Unknown | parse | Unknown route after host flag parsing | |
| Received | Invalid | parse | Invalid host flags or malformed arguments under the selected host-owned schema | |
| BuiltinReady | Refused | bind_builtin | Canonical handler unavailable in the bootstrap distribution | |
| AwaitingProvider | ExecutableReady | resolve | Active provider with an absolute entrypoint and validated declared arguments, where applicable | |
| AwaitingProvider | Refused | resolve | No active provider for the reservation | |
| AwaitingProvider | Invalid | resolve | Active provider with an absolute entrypoint and malformed arguments under its admitted schema | |
| AwaitingProvider | Failed | resolve | Active provider with an unusable entrypoint | |
| OfflineReady | Completed | render | Result written | |
| OfflineReady | Failed | render | Result encoding or write failed | |
| ExecutableReady | Running | start | Child spawned | |
| ExecutableReady | Failed | start | Spawn failed | |
| Running | Completed | finish | Wait returned a permitted exit or signal status | |
| Running | Failed | finish | Wait failed or returned an unsupported status | |

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-049-AC-1 | Help, version, and completion produce a result with zero provider lookups. | Test |
| FR-049-AC-2 | With valid host flags, an unknown route exits with `command_not_found`. An invocation that fails its host-owned argument schema exits Invalid. Both terminate before provider lookup. | Test |
| FR-049-AC-3 | When an invocation has valid host flags and selects an inactive reservation, the resolver is queried once and the host terminates Refused with activation guidance, regardless of remaining provider arguments. | Test |
| FR-049-AC-4 | When a selected provider has a relative path or an absolute path that fails to spawn, the host terminates Internal with `provider_failed`. | Test |
| FR-049-AC-5 | An available executable receives native arguments. A permitted exit status or Unix signal status becomes the invocation's status. A child exit with the reserved command-not-found status terminates Internal. | Test |
| FR-049-AC-6 | A failed write of an offline result terminates Internal with `output_failed`. | Test |
| FR-049-AC-7 | The alias and canonical spellings bind the same built-in route with the same validated arguments. If the bootstrap distribution has no handler for that route, it terminates Refused with `provider_unavailable`. | Test |

## Dependencies

- [Rust IX host contract](./FR-047-rust-host-contract.md)
- [Rust IX host and module boundaries](../../architecture/ADR-001-rust-ix-host.md)
