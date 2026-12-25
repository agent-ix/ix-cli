---
id: FR-089
title: "Deliver telemetry only while consent is active"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-087"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-088"
    type: requires
---

# FR-089: Deliver telemetry only while consent is active

## Description

The Rust host shall deliver authorized events through a typed exporter interface. The host uses the shipped local exporter and accepts an injected implementation of that interface.

## Behavior

- When the final command outcome is known, the host shall recheck consent before starting delivery of the single pending event. Observed withdrawal discards the pending event and suppresses exporter initialization and delivery.
- When the selected operation explicitly requests offline execution, the host shall suppress exporter initialization and delivery.
- The delivery boundary shall attempt export once per admitted event without retries, background delivery, or a persistent queue. An exporter receives only the event. Exporter errors are represented by typed telemetry dispositions and produce zero CLI diagnostics or result changes.
- When the shipped local exporter succeeds, it shall atomically publish one complete event at the fixed, owner-protected local destination. It shall refuse a destination whose directories or files cannot be verified. The retained file contains only the last successfully published event. The shipped host has zero telemetry network transport.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-089-AC-1 | After opted-in operation start, removing the consent file, replacing it with false or an unsafe file, or withdrawing consent at the library boundary gives zero exporter initializations and deliveries. A subsequent authorized invocation delivers only its own event. Explicit offline routes initialize and call zero exporters. | Test |
| FR-089-AC-2 | A recording exporter is attempted once after the command outcome is fixed. A failed initialization and a failed delivery each preserve successful and failing command status and byte-for-byte stdout and stderr. Failure causes zero retries. | Test |
| FR-089-AC-3 | The shipped exporter publishes one complete, parseable event in an owner-only file under an owner-only telemetry directory. Repeated and concurrent successful writes leave one complete event. Injected failure before publication preserves the prior record. Unsafe directory and file aliases and permissions produce zero writes to the protected targets. | Test |
| FR-089-AC-4 | The shipped export path has no network exporter, destination setting or telemetry transport initialization. | Inspection |

## Dependencies

- [Telemetry design](../../architecture/ADR-002-opt-in-telemetry.md)
