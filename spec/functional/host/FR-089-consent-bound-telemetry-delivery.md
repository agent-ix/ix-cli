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

- When the final command outcome is known, the host shall recheck consent before starting delivery of the single pending event. Withdrawal observed before exporter admission discards the pending event and suppresses exporter initialization and delivery.
- When the selected operation explicitly requests offline execution, the host shall suppress exporter initialization and delivery.
- The host shall isolate the final consent check, exporter initialization and export in one process-owned worker for an eligible completion. The calling thread limits its telemetry wait to a total 50 ms budget and returns immediately on a reported terminal disposition. It returns without joining the worker at expiry. The operating system controls process termination, which can be delayed by uninterruptible kernel I/O. Exporter errors are typed dispositions and produce zero CLI diagnostics or result changes.
- The delivery boundary shall attempt export once per admitted event. An exporter receives only the event. Expiry prevents exporter initialization, a new export attempt or a new publication. An admitted publication is eligible to finish. The host uses zero retries, persistent queues or telemetry network transport.
- When the shipped local exporter succeeds, it shall atomically publish one complete event at the fixed, owner-protected local destination. It refuses a destination whose directories, files or filesystem cannot be verified under the admission rule for file-backed consent. Normal readers consume only the last published record.
- If export is interrupted before publication, then the exporter shall leave at most one owner-only staging file of at most 256 bytes. A later authorized writer discards the remaining stage before preparing its own event.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-089-AC-1 | After opted-in operation start, removing the consent file, replacing it with false or an unsafe file, or withdrawing consent at the library boundary before exporter admission gives zero exporter initializations and deliveries. In a separate fixture the same withdrawal immediately after admission permits the single admitted attempt. A subsequent authorized invocation delivers only its own event. Explicit offline routes initialize and call zero exporters. | Test |
| FR-089-AC-2 | A recording exporter is attempted once after the command outcome is fixed. A failed initialization and a failed delivery each preserve successful and failing command status and byte-for-byte stdout and stderr. Failure causes zero retries. | Test |
| FR-089-AC-3 | The shipped exporter publishes one complete, parseable event in an owner-only file under an owner-only telemetry directory. Repeated and concurrent successful writes leave one complete event. Injected failure before publication preserves the prior record. Unsafe directory and file aliases and permissions produce zero writes to the protected targets. | Test |
| FR-089-AC-4 | The shipped export path has no network exporter, destination setting or telemetry transport initialization. | Inspection |
| FR-089-AC-5 | A deterministic clock exercises the caller's 50 ms wait budget. A reported failure ends the wait immediately. Advancing past expiry before export admission or publication admission prevents that step. In subprocess fixtures, an interruptible barrier pauses the worker during exporter initialization and separately during a sink operation. Observe the fixture exit with expected streams and status while each barrier remains held. | Test |
| FR-089-AC-6 | Kill the assembled fixture process at a confirmed staging-write barrier before rename. Before any later authorized write, the prior complete record is the only published event. At most one owner-only staging file of at most 256 bytes remains. A disabled invocation leaves both files unchanged. The next authorized write publishes its own observation and clears the abandoned stage. | Test |

## Dependencies

- [Telemetry design](../../architecture/ADR-002-opt-in-telemetry.md)
