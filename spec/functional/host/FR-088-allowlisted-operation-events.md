---
id: FR-088
title: "Project operations into allowlisted telemetry events"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-087"
    type: requires
---

# FR-088: Project operations into allowlisted telemetry events

## Description

The shared telemetry library shall expose one typed event contract for approved CLI operations.

## Behavior

- When an opted-in native operation completes, the host shall construct one event from its registered operation identifier, elapsed-duration bucket and typed final outcome.
- The event API shall accept a closed operation identifier, a bucket derived from monotonic elapsed time, and a closed outcome. Aliases map to the same identifier as their canonical routes.
- The encoded event shall have exactly `operation`, `duration_bucket` and `outcome`. The event API excludes extensible fields, arbitrary caller text, timestamps, invocation identifiers, arguments, paths, environment data, identities, content, provider replies and credential material.
- The shared operation catalog shall own the identifiers for both native host and standalone producers. Adding an identifier requires a reviewed catalog entry bound to a specific operation. The standalone workflow verification operation uses `flow_verify`.
- While a route has no registered telemetry identifier, the host shall create no event. Help, version, completion, update, doctor, module, element and local routes and rejected or unknown invocations have no registration in this delivery.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-088-AC-1 | Recording exporters receive exactly one event for each eligible completion tested, including success and typed failure. An alias and its canonical route produce the same identifier. Inspections, routes without a registered identifier, and rejected or unknown invocations create zero events. | Test |
| FR-088-AC-2 | Deterministic elapsed-time inputs exercise zero, the values immediately below each bucket boundary, the boundaries and a large duration. The exported buckets match the contract. | Test |
| FR-088-AC-3 | The encoded event has exactly the three declared fields with values from their closed vocabulary. Recognizable query, argument, path, environment and provider diagnostic fixtures are absent from event debug and serialization output. | Test |
| FR-088-AC-4 | A consumer integration test models standalone `ix-flow verify` using only the shared crate's public API, typed consent and a recording exporter. A verified fixture emits `flow_verify` with the supplied typed outcome and measured duration bucket. Disabled or withdrawn consent delivers zero events. A distinctive fixture run ID and path are absent from the event. | Test |

## Dependencies

- [Telemetry design and field values](../../architecture/ADR-002-opt-in-telemetry.md)
