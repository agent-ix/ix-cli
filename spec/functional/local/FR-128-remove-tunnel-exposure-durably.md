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

Under the per-release guard, check the shared legacy entry under the compatible settings lock. Absent or exactly bound entries permit removal. A mismatched or changed binding refuses before Helm. Persist a removal marker, then clear the matching legacy value before invoking Helm. If either durable write fails, report pending state and stop. Remove precisely the owned toggle and projected hosts using the recorded applied projection, including an out-of-suffix override or prior derived domain. For a legacy-only entry, validate the resolved legacy hostname and observed projection against independently configured values before deletion. Refuse ambiguous ownership. Keep the base domain in the shared list when a sibling still has its own tunnel toggle on. Keep LAN, sibling and independently owned values.

An unexpose for a name with neither a native record nor a legacy entry reports that no managed exposure exists and changes nothing.

Unexpose can remove a proven owned route even if admission to create it is unavailable. If application is pending, observe which recorded projection is present. For conclusive prior or proposed evidence, persist the exact observed owned projection as the removal target. If observation is mixed or unknown, retain pending evidence and refuse Helm mutation. If the owned route is conclusively absent, complete removal after the durable legacy update.

Persist the marker until deployment observation confirms absence. If readback, cleanup or final publication fails, leave removal pending. Future Rust installation, restart and deployment reconcile markers before active intents. A subsequent legacy restart reads the cleared entry. An already running older legacy writer may have captured stale intent. Treat coexistence with such a writer as outside the observable transaction and require compatible coordination for shared-root mutation.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-128-AC-1 | Unresolved legacy entries and changing bindings refuse before Helm. Explicit resolution clears compatible legacy state before the Helm call and the later npm restart does not expose the release. | Test |
| FR-128-AC-2 | An interruption after Helm removal leaves a marker. Rust restart before explicit retry does not restore the route and later confirms absence. | Test |
| FR-128-AC-3 | Cleanup removes the exact owned prior domain and custom hostname. Unrelated same-suffix hosts, siblings and same-name releases on other keys stay intact. | Test |
| FR-128-AC-4 | After an uncertain replacement, fresh unexpose removes the conclusively observed prior or proposed projection and preserves independently owned hosts. A missing routing profile still permits proven cleanup. Mixed or unknown observation retains pending evidence and makes zero Helm writes. | Test |

## Dependencies

- [FR-055](./FR-055-identity-and-tunnel-reconciliation.md) supplies the existing local contract.
- [FR-127](./FR-127-apply-verified-exposure.md) defines pending application evidence.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
