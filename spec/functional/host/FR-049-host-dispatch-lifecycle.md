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

The Rust IX host shall advance each command-line invocation from parsing to one terminal outcome. The invocation carries a typed operation after route selection. Native aliases resolve to the same canonical route as their target. Module routes, including the optional reservations, require an active registration from the installation set.

## Inputs

- Native arguments retain OS string boundaries until a selected operation requires a typed value.
- A selected operation is help, version, completion for a supported shell, a built-in invocation, or a module invocation.
- A built-in invocation carries its canonical route and validated arguments. Alias selection preserves the target's argument values and global settings.
- A module invocation carries an admitted route, the native arguments that follow the route path, and any explicit configuration root.
- The module registry is a snapshot of active command roots. Each registration pairs an admitted module with the authority bound to its receipt and activation. It also records ineligible roots with the reason they cannot run.

## Outputs

- The process status is a kit outcome, the reserved command-not-found status, a permitted executable status, or the shell status of the signal that cancelled the invocation.
- A host diagnostic carries a stable error code and a display message. Process failures identify the spawn or wait phase. Protocol failures identify the reason and the exchange phase.

## Operations

### parse

Resolve the host flags and identify the route. When a route uses a host-owned argument schema, the host shall validate against that schema before selecting the operation. An unknown route terminates with `command_not_found`. Malformed host-owned arguments terminate with `invalid_invocation`.

Built-in roots take precedence over the module registry, and the registry rejects a module that claims one. Version and built-in routes never read the module registry. Help and completion read its admitted static metadata.

### bind_builtin

Resolve the canonical invocation to its built-in handler. When that handler is unavailable in the bootstrap distribution, the host shall terminate Refused with `provider_unavailable`.

### resolve

Look up the command root in the module registry, then select the one admitted route whose path begins the remaining arguments. A reservation without a registration returns `provider_unavailable`. An ineligible root returns its recorded reason. An unknown path under an active root returns `command_not_found`. An incomplete path displays that group's static help.

The host shall validate the arguments that follow the route path against the admitted argument metadata before launch. A structured route accepts only declared UTF-8 arguments. For a passthrough route, an argument that the metadata does not declare ends host validation, and the complete remaining argument list is passed unchanged. A missing required argument or option value is Invalid in both modes. Completion values are suggestions and do not restrict accepted values.

`--help` displays the route's static help, unless the manifest declares that option or the option follows `--` or an undeclared argument. `-h` follows the same rule.

### render

Write an offline result to stdout. A write failure returns `output_failed` with the kit Internal outcome.

The user's shell evaluates a completion script, so no admitted text may run as code there. The host shall omit from the script each completion value that contains a character other than an ASCII letter, a digit or one of `_-./:@+,`. Such a value stays in the route's help and remains accepted as an argument. The host shall quote admitted help text for the selected shell.

### start

The registered authority starts the executable while it holds the short authorization lease of [FR-064](../modules/FR-064-authorize-module-use.md). It confirms the receipt, activation, trust and the route's declared configuration and secret requirements, then supplies the pinned artifact directory. The admitted entrypoint must lie inside that directory. The host shall retain the artifact pin until the direct child exits, including when supervision fails. A refusal returns the authority's reason with zero spawns. A launch failure returns `provider_failed`.

The child receives the invocation working directory and an environment built from an allowlist: `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TERM`, `COLORTERM`, `NO_COLOR`, `IX_THEME`, `LANG`, `LANGUAGE`, `LC_*`, `TZ`, `TMPDIR`, the XDG base directories, `IX_CONFIG_ROOT`, and the variables Windows needs to start a process. `--config-root` overrides an inherited `IX_CONFIG_ROOT`. The routes of [FR-170](../optional/FR-170-reserve-optional-roots.md) receive the additional variables listed there, and the first-party tool modules of [FR-201](../optional/FR-201-tool-module-environment.md) receive those of their row. Every other host variable is withheld.

A passthrough child receives the native arguments that follow the route path and inherits the standard streams. A structured child starts without arguments and receives the invocation in the first protocol frame.

### supervise

A structured child leads its own process group on Unix or job on Windows. The host drains stdout and stderr concurrently, streams progress and diagnostics through its stderr renderer, and applies the readiness and completion deadlines of the locked contract. It retains at most the contract's stderr limit and reports truncation. While a readiness or completion deadline runs, the host shall not write to its own output, so a blocked reader cannot delay the deadline.

The host reads the child's stdout to its end before it reports an exit, waiting at most one second for the other event once either has occurred. An unsuccessful exit without a terminal report is therefore always `unclean_exit`.

A passthrough child shares the host's process group when the host has a controlling terminal, so that terminal signals and job control reach it directly. The host then forwards termination and hangup signals to the child. Without a controlling terminal the child leads its own group and the host forwards interrupt, quit, termination and hangup signals to that group.

A signal that the host inherited as ignored stays ignored. A signal that the host cannot act on within the cancellation grace, because its output, the authority or an operation provider blocks, kills the owned process tree and ends the host by that signal's default action. The same applies when a cancelled exchange has not ended the invocation within three times the grace.

For each broker request the host shall confirm that the direct child is running, then ask the authority to operate. While the authority holds its short lease, the host shall match the grant's operation and audience against the first provider registered for that operation, validate the parameters, and only then let the provider look up the credential and start the operation. The lease ends when the operation starts. The reply arrives while the host continues to supervise the child.

On a protocol failure or a cancellation the host shall withhold the report, signal the owned process tree, escalate to a kill after the contract's cancellation grace, and reap the direct child. Cancellation sends the cancel frame first. A forwarded passthrough signal has the same escalation.

### finish

Wait for the direct child. For passthrough, preserve its permitted exit code or the Unix shell exit status for signal termination. A wait failure or unsupported child status returns `provider_failed` with the kit Internal outcome.

For a structured route, release the report only after the contract's completed exchange. Write the exact payload of an `ok` or `partial` report to stdout followed by a line feed. Report `refused`, `invalid` and `internal` messages as diagnostics. Each status maps to the kit outcome of the same name. A cancelled exchange returns `operation_cancelled` with the shell status of its signal.

## States

| State | Description |
|---|---|
| Received | The host has the native invocation arguments. |
| OfflineReady | A display or host-owned operation can run without starting a provider. |
| BuiltinReady | A validated built-in invocation carries a canonical route and argument values. |
| AwaitingProvider | The host has selected a root that requires a module registration. |
| ExecutableReady | An admitted route has validated arguments and a bound authority. |
| Running | The host started the selected child and owns its supervision. |
| Stopping | The host signalled the owned process tree and withholds any report. |
| Completed | Terminal. The host wrote a result or observed a permitted child status. |
| Unknown | Terminal. Command lookup returned the reserved command-not-found status. |
| Invalid | Terminal. Argument validation returned the kit Invalid outcome. |
| Refused | Terminal. A required provider or built-in handler was unavailable, or the authority refused the launch. |
| Cancelled | Terminal. The host returned the shell status of the cancelling signal. |
| Failed | Terminal. The host returned the kit Internal outcome for an execution, protocol or output failure. |

## Transitions

| From | To | Trigger | Guard | Emits |
|---|---|---|---|---|
| Received | OfflineReady | parse | Valid host-owned offline operation | |
| Received | BuiltinReady | parse | Valid built-in invocation | |
| Received | AwaitingProvider | parse | Valid host flags followed by a reserved or registered root | |
| Received | Unknown | parse | Unknown route after host flag parsing | |
| Received | Invalid | parse | Invalid host flags or malformed arguments under the selected host-owned schema | |
| BuiltinReady | Refused | bind_builtin | Canonical handler unavailable in the bootstrap distribution | |
| AwaitingProvider | ExecutableReady | resolve | Active route with valid declared arguments | |
| AwaitingProvider | OfflineReady | resolve | Static help requested for an active group or route | |
| AwaitingProvider | Unknown | resolve | Active root without the requested path | |
| AwaitingProvider | Refused | resolve | No active registration, or an ineligible root with a refusal reason | |
| AwaitingProvider | Failed | resolve | Installation state that cannot be read or validated | |
| AwaitingProvider | Invalid | resolve | Malformed arguments under the admitted metadata | |
| OfflineReady | Completed | render | Result written | |
| OfflineReady | Failed | render | Result encoding or write failed | |
| ExecutableReady | Running | start | Authority granted the launch and the child spawned | |
| ExecutableReady | Refused | start | Authority refused the launch | |
| ExecutableReady | Failed | start | Spawn failed, or the authority could not validate its state or artifact | |
| Running | Stopping | supervise | Protocol failure or cancellation signal | |
| Running | Completed | finish | Permitted passthrough status or completed exchange | |
| Running | Failed | finish | Wait failed, status unsupported, or result write failed | |
| Stopping | Cancelled | finish | A signal cancelled a structured exchange and the child was reaped | |
| Stopping | Completed | finish | A signalled passthrough child exited with a permitted status | |
| Stopping | Failed | finish | The exchange failed and the child was reaped | |

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-049-AC-1 | Version produces a result without reading the module registry. Help and completion produce a result from static metadata with zero launch or operation requests. | Test |
| FR-049-AC-2 | With valid host flags, an unknown route exits with `command_not_found`. An invocation that fails its host-owned argument schema exits Invalid. Both terminate before any launch request. | Test |
| FR-049-AC-3 | When an invocation has valid host flags and selects an inactive reservation, the registry is read once and the host terminates Refused with activation guidance, regardless of remaining provider arguments. | Test |
| FR-049-AC-4 | When a leased executable fails to spawn, the host terminates Internal with `provider_failed` and the `spawn` phase. | Test |
| FR-049-AC-5 | An available executable receives native arguments. A permitted exit status or Unix signal status becomes the invocation's status. A child exit with the reserved command-not-found status terminates Internal. | Test |
| FR-049-AC-6 | A failed write of an offline result terminates Internal with `output_failed`. | Test |
| FR-049-AC-7 | The alias and canonical spellings bind the same built-in route with the same validated arguments. If the bootstrap distribution has no handler for that route, it terminates Refused with `provider_unavailable`. | Test |
| FR-049-AC-8 | Root help, group help, route help and completion list active module routes and declared arguments with zero launch requests. An ineligible root is absent from all of them, and its exact invocation returns the recorded reason. A module that claims a built-in root is rejected at registration, and admission rejects every built-in root when given the host's reserved roots. | Test |
| FR-049-AC-9 | A child receives allowlisted variables and the explicit configuration root. A host variable outside the allowlist is absent from both child modes. | Test |
| FR-049-AC-10 | A structured child that completes its exchange yields one result: `ok` and `partial` write the exact payload to stdout, and all five statuses exit with the matching kit outcome. Progress reaches stderr before the child completes. | Test |
| FR-049-AC-11 | A malformed, oversized or out-of-order frame, a missed readiness or completion deadline, an unsuccessful exit, and a descendant that holds a pipe each terminate Internal with `protocol_error`, the typed reason and an empty stdout. Repeated runs of a child that exits unsuccessfully without a terminal report all give `unclean_exit`. The host returns within the deadline plus grace, and the child and its group no longer run. Stderr beyond the retained limit is drained and reported as truncated. | Test |
| FR-049-AC-12 | A signal during a structured exchange yields the cancel frame, then termination of the owned tree, and `operation_cancelled` with status 128 plus the signal and an empty stdout. A child that ignores both is killed after the grace. A passthrough child without a controlling terminal receives the signal and its own status decides the exit. | Test |
| FR-049-AC-13 | An authority refusal produces zero spawns and the refusal's reason. An admitted entrypoint outside the leased directory returns `artifact_mismatch` with zero spawns. The authority lease ends when the child starts, and the artifact pin is dropped only after the child exits, including when the host abandons a running child. | Test |
| FR-049-AC-14 | A broker request without a matching current grant, registered provider, audience or valid parameters receives the typed denial with zero credential lookups. A granted request returns only the projected result, and the host continues to supervise while it runs. After a revocation the same child's next request is denied. | Test |
| FR-049-AC-15 | Undeclared passthrough arguments reach the child unchanged, including non-UTF-8 bytes. Undeclared, missing or non-UTF-8 structured arguments exit Invalid with zero launch requests. | Test |
| FR-049-AC-16 | Completion values and help text that contain command substitutions, quotes and separators run no command when the generated Bash, Zsh or Fish script is loaded and completes that argument. The script contains only the inert values. Route help lists every value and the route accepts each of them. | Test |
| FR-049-AC-17 | With a controlling terminal, the host's own selection places a passthrough child in the host's process group. A terminal interrupt reaches the child once, and a termination signal sent to the host reaches the child. Without a controlling terminal the same selection gives the child its own group. | Test |
| FR-049-AC-18 | When the host's stderr has no reader capacity during a structured exchange, one termination signal kills the owned tree and ends the host by that signal. A hangup that the host inherited as ignored does not interrupt a structured exchange. | Test |

## Dependencies

- [Rust IX host contract](./FR-047-rust-host-contract.md)
- [Rust IX host and module boundaries](../../architecture/ADR-001-rust-ix-host.md)
- [Module use authorization](../modules/FR-064-authorize-module-use.md)
- [Structured executable protocol](https://github.com/agent-ix/ix-module/blob/main/spec/functional/FR-002-structured-executable-protocol.md)
