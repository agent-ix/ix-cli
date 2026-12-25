---
id: FR-127
title: "Apply only the selected entry's tunnel exposure"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-011"
    type: satisfies
---
# FR-127: Apply only the selected entry's tunnel exposure

## Description

When explicit exposure is admitted, the controller SHALL mutate only the selected release's owned tunnel projection.

## Behavior

An umbrella exposes its declared entry subchart through `<entry>.ix-service.ingress`, and a service through `ix-service.ingress`. Missing or unsupported chart metadata refuses the operation. Resolve the exact installed version and current values from the existing deployment provider. Reuse them to build a minimal overlay. Preserve LAN-facing settings, unrelated hosts, sibling values and other owners' tunnel settings. A caller-supplied host must be a validated fully qualified name and within admitted routing authority. Store its owned contribution explicitly so removal can identify the same host. Require evidence in the admitted fixture/provider that the rendered route reaches the intended entry without exposing opted-out sibling services.

Persist pending application evidence before calling Helm. Promote to active intent only after Helm and observed routing confirm the owned projection. A denied write or ambiguous Helm outcome cannot authorize automatic new exposure.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-127-AC-1 | Service and umbrella fixtures produce the exact intended ingress patch. Missing entry metadata and observed host conflicts cause zero Helm writes. | Test |
| FR-127-AC-2 | Explicit and derived names reach only the selected entry, preserve unrelated values and produce the observed hostname. An unauthorized explicit host is refused. | Test |
| FR-127-AC-3 | A post-Helm observation or state-write failure leaves pending evidence and no active intent. Restart observes pending work without silently creating a public route. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
