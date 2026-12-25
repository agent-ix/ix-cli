---
id: FR-128
title: "Durably remove the owned tunnel exposure"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: requires
---
# FR-128: Durably remove the owned tunnel exposure

## Description

When unexpose targets an existing or legacy exposure, the controller SHALL durably record removal before mutating Helm.

## Behavior

Under the per-release guard, check the shared legacy entry under the compatible settings lock. Absent or exactly bound entries permit removal. A mismatched or changed binding refuses before Helm. Persist a removal marker, then clear the matching legacy value before invoking Helm. If either durable write fails, report pending state and stop. Remove precisely the owned toggle and projected hosts using the recorded applied projection, including an out-of-suffix override or prior derived domain. For a legacy-only entry, validate the resolved legacy hostname and observed projection against independently configured values before deletion. Refuse ambiguous ownership. Keep LAN, sibling and independently owned values.

Persist the marker until deployment observation confirms absence. If readback, cleanup or final publication fails, leave removal pending. Future Rust installation, restart and deployment reconcile markers before active intents. A subsequent legacy restart reads the cleared entry. An already running older legacy writer may have captured stale intent. Treat coexistence with such a writer as outside the observable transaction and require compatible coordination for shared-root mutation.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-128-AC-1 | Unresolved legacy entries and changing bindings refuse before Helm. Explicit resolution clears compatible legacy state before the Helm call and the later npm restart does not expose the release. | Test |
| FR-128-AC-2 | An interruption after Helm removal leaves a marker. Rust restart before explicit retry does not restore the route and later confirms absence. | Test |
| FR-128-AC-3 | Cleanup removes the exact owned prior domain and custom hostname. Unrelated same-suffix hosts, siblings and same-name releases on other keys stay intact. | Test |

## Dependencies

- [FR-055](./FR-055-identity-and-tunnel-reconciliation.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
