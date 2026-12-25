---
id: FR-090
title: "Keep credential failure material out of host observations"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-088"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-089"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-083"
    type: requires
---

# FR-090: Keep credential failure material out of host observations

## Description

When a credential operation fails, the assembled Rust host shall expose the sanitized typed failure through its diagnostics and the allowlisted operation outcome through any authorized telemetry.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-090-AC-1 | A test drives native dispatch through a real credential route with a backend failure injected before production sanitization. The backend confirms it returned an error containing distinct synthetic credential and raw diagnostic sentinels. With consent enabled, the route returns the expected typed failure and the exporter records one event containing the expected operation and outcome. Neither sentinel appears in stdout, human or JSON stderr, event debug or serialization, or the shipped sink's record. Disabled, revoked and failing-exporter runs preserve the expected command status and streams. | Test |
| FR-090-AC-2 | An assembled `marketplace refresh` fixture provisions a source-bound synthetic authorization. A loopback TLS server observes exactly one request to the registered private endpoint with the exact authorization, then returns HTTP 403 with a distinct body sentinel. The host returns `refused` with `catalog_fetch_failed` and records one `marketplace_refresh` event with outcome `refused`. Both streams and the event omit authorization, private locator, publisher and response body. Only the diagnostic may identify the source by its registered ID. The failing source publishes no new snapshot. Its seeded prior snapshot stays byte-for-byte identical, and a cold run leaves its snapshot absent. | Test |

## Dependencies

- [Declared credential resolution](../secrets/FR-078-resolve-declared-credentials.md)
- [Private catalog authorization](../secrets/FR-083-source-bound-catalog-credentials.md)
