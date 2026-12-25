---
id: FR-204
title: "Take over the shared state at switch-over"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-079"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-080"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Take over the shared state at switch-over

## Description

When the Rust `ix` is installed as the default, it shall become the writer of
the shared configuration, secret store and cluster state that the npm `ix`
wrote.

## Behavior

Takeover ends the read-only rule of
[FR-080](../secrets/FR-080-shared-age-store.md) for the shared age store. No
value is re-entered and no cluster is recreated. Until takeover, the npm `ix`
stays the only age writer and FR-080 applies. Every write keeps a form that the
last npm release reads. Planned in AGE-2381.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-204-AC-1 | On a home written by the last npm release, the Rust `ix` reads every setting and secret, sets and removes a secret, and the last npm release then reads the result. | Test |
| FR-204-AC-2 | A failed or interrupted write leaves the earlier store readable by both. | Test |
| FR-204-AC-3 | A cluster created by the npm `ix` answers status, stop, start and teardown under the Rust `ix`. | Test |
| FR-204-AC-4 | A stored telemetry, update-check or external-domain value of `true` that the npm `ix` may have coerced from `false` is reported at takeover for the operator to confirm. | Test |

## Dependencies

- [Distribution update and parity](./FR-057-distribution-update-and-parity.md)
