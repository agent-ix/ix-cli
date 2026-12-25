---
id: FR-123
title: "Reconcile the verified cloudflared workload"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-011"
    type: satisfies
---
# FR-123: Reconcile the verified cloudflared workload

## Description

When tunnel up is admitted, the controller SHALL converge the named `platform/cloudflared` installation on the verified target.

## Behavior

Bind the installed release or admitted chart receipt and the selected Kubernetes context before writes. Verify chart support for the required in-cluster credential Secret reference and routing contract. Refuse unknown or incompatible releases before mutating resources. Bind an exact Secret reference through typed stdin-based API writes, and pass that reference to Helm. Wait within the documented ten-minute rollout budget and distinguish ready, failed and outcome-unknown. Retry observes release, credential binding and rollout before deciding which operation is needed. Do not take ownership of an unrelated object.

The Cloudflare management account, edge DNS and remote tunnel configuration remain operator-managed. A ready Kubernetes workload reports workload readiness only.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-123-AC-1 | Missing or incompatible artifacts and a conflicting preexisting Secret or workload cause zero writes. | Test |
| FR-123-AC-2 | A verified compatible fixture receives only its own bound release and credential reference. A matching ready installation is retained on retry. | Test |
| FR-123-AC-3 | A failure after Secret publication or an unknown rollout reports its last confirmed stage. Retry observes the same target and reconciles only missing work. Successful workload readiness does not claim remote edge connectivity. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
