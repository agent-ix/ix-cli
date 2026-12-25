---
id: FR-121
title: "Read and change the tunnel base domain"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
---
# FR-121: Read and change the tunnel base domain

## Description

When `ix tunnel domain` runs, the host SHALL report the resolved tunnel base domain or validate and atomically write the requested value.

## Behavior

Use the native local settings snapshot and transaction. The shipped default is `agent-ix.dev`. A diagnosed legacy invalid value may resolve to the schema default under the existing configuration policy. A user-supplied setting requires a valid multi-label DNS suffix. The command updates only the tunnel base-domain key and performs no provider mutation. Derived `ExposureIntent` resolves against the new bound setting during its next reconciliation. Explicit hostnames keep their values. The resolved hostname requires the current `RoutingAdmission` from FR-127 before any route write. Missing or denied admission preserves the existing active intent and recorded applied projection.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-121-AC-1 | A read returns the configured or default value and invokes zero Kubernetes, Helm and credential providers. | Test |
| FR-121-AC-2 | A valid set preserves all neighboring settings. Invalid input, a competing write and write failure leave the previous setting intact. | Test |
| FR-121-AC-3 | After an admitted domain change, reconciliation replaces only the prior owned derived hostname. Explicit overrides and LAN rules retain their values. A syntactically valid domain outside the routing profile produces zero route writes and preserves the active intent and applied projection. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [FR-127](./FR-127-apply-verified-exposure.md) defines hostname admission.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
