---
type: ADR
id: ADR-004
title: "Explicit lifecycles, typed events and shared contracts"
status: proposed
relationships:
  - target: "ix://agent-ix/ix-cli/spec/architecture/ADR-001"
    type: "relates_to"
---

# ADR-004: Explicit lifecycles, typed events and shared contracts

## Status

Proposed, 2026-12-25. [AD-004](../assurance/AD-004-application-lifecycles.md) holds the state machines and the gap list.

## Context

The Rust application already models many conditions as closed enums. Module publication and release application are the strongest examples. Other lifecycles are spread over booleans, optional fields, rendered text and file presence. Three problems follow:

- Four progress shapes exist: `DeployEvent`, `InitProgress`, `ModuleEvent` and direct terminal records. Module publication, cluster power, identity, tunnel, secrets and update emit no event.
- A status command and a module operation each project the same cluster health through their own types.
- An unproven condition can reach the operator as a healthy one. A crash-looping pod has the phase `Running`, so it is absent from the unhealthy rows.

## Decision

**State.** Each lifecycle has one closed state enum in its domain crate. Transitions are matched exhaustively, without a wildcard arm. A state that ix can observe is derived from its authority on each read and is never cached as authority. Only a state that no authority can prove is persisted.

**Unknown.** Each observed lifecycle has an `Unknown` state with a stable reason code. Unreadable, malformed, denied or contradictory evidence maps to `Unknown`. It never maps to absent, empty, ready or halted.

**Events.** A domain operation emits one typed event for each state change. It emits the event after the evidence for the new state exists. Presentation, telemetry and JSON results read events and read nothing else from a running operation. An event consumer cannot fail or delay an operation.

**Contracts.** One type crosses each boundary. The crate that defines the meaning owns the type. Consumers import it.

**Shared leaf.** A new crate `ix-lifecycle` owns `Transition`, `EventSink` and `Clock`. It has no dependency on another `ix-*` crate. Domain crates own their states and events.

**Effects.** Every process, network, credential, clock and authoritative file effect of a lifecycle passes a trait that its domain crate owns.

**Errors.** Each domain crate exposes a `Copy` code enum with `as_str`. The host maps codes to exit outcomes in one exhaustive function per crate and never spells a code of another crate.

## Consequences

- Events are not a journal. A crash loses them, and recovery reads the authority again.
- JSON consumers get a versioned contract. Text output can change without a contract change.
- The persisted receipt format gains one field, which needs a new format version. See gap G-07 in AD-004.
- The host loses its identity logic to a library crate. The binary keeps composition, parsing and presentation.

## Alternatives Considered

- **A generic state-machine framework.** It adds an abstraction over transitions that each domain guards differently. Plain enums and exhaustive matches are easier to audit.
- **A persisted event log as the source of truth.** Docker, Kubernetes and Helm own the real state. A second record would go stale after any external change.
- **One application-wide state enum.** It would join lifecycles that change independently and force every crate to depend on it.
- **Shared types in `ix-cli-kit`.** The kit is a separate repository with more consumers. The new types have consumers only in this workspace.
