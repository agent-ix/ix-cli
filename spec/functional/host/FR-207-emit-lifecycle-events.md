---
id: FR-207
title: "Emit typed lifecycle events"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-004"
    type: references
---

# Emit typed lifecycle events

## Description

When a lifecycle operation changes a state, its domain crate shall emit one typed event. The host shall produce progress, JSON results and telemetry from these events.

## Behavior

Each domain crate shall define a closed event enum. An event for a state change shall carry the subject, the former state and the new state. The crate shall emit it after the evidence for the new state exists and before the next effect on that subject.

The last event of an operation shall be `Finished` with the shared report of the operation. An operation that ends with an error shall emit `Finished` with the partial report and the error code.

The module report has four variants. `Installed` carries the catalog plan
and the resulting publication. `Published` carries a publication for other
module changes. `Listed` carries the exact listing rows. `Failed` carries the
stable code and the last durable publication, when one exists. The host reads
these values from the event for both human and JSON output.

The host shall wrap domain events in `AppEvent`. The console, the JSON encoder and the telemetry projection shall read `AppEvent` only. If a consumer fails, then the operation shall continue with the same effects and the same outcome.

An event shall not contain a credential or raw provider output. The host shall bound and sanitize text from a module before it renders that text.

When `--json` is selected, the host shall print the report of `Finished` as one JSON value without an envelope. A status read shall emit only `Finished`. No command prints the event stream.

Events are not a recovery record. A new process shall read the authority of each lifecycle.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-207-AC-1 | Install and activate a module, stop and start a cluster, apply and halt a release, seed identity, expose and unexpose a host. Each emits the exact ordered transitions of AD-004 and one `Finished` event. | Test |
| FR-207-AC-2 | Fail each operation at each effect. No event claims a state whose evidence is missing. `Finished` carries the partial report and the stable code. | Test |
| FR-207-AC-3 | Use a sink whose output is closed. The provider requests and the exit code equal those of a working sink. | Test |
| FR-207-AC-4 | Put canary credentials in every credential source and in provider replies. No event, rendered text or JSON report contains a canary. | Test |
| FR-207-AC-5 | With `--json`, stdout holds exactly the report that `Finished` carried, for a successful and a failed operation. A status read emits one `Finished` event and no transition. | Test |

## Dependencies

- [FR-088](./FR-088-allowlisted-operation-events.md) limits what telemetry reads from `Finished`.
