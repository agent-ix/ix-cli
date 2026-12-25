---
id: FR-124
title: "Remove only the selected cloudflared installation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
---
# FR-124: Remove only the selected cloudflared installation

## Description

When `ix tunnel down` is invoked, the controller SHALL remove only the verified target's cloudflared installation.

## Behavior

Resolve authoritative Helm absence separately from denied or unavailable observation. An absent release is an idempotent success. After confirmed uninstall, remove only a chart-external credential object with matching verified native ownership and no surviving deployment reference. A provider-managed or shared Secret is ineligible for automatic deletion. Keep application exposure intent, application releases, ingress rules and LAN settings so a later up can reconcile them. A timeout or interrupted cleanup returns the last confirmed stage and retry identifies the exact remaining resource.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-124-AC-1 | Confirmed release absence succeeds without uninstall. A denied or malformed read does not imply absence and makes zero destructive calls. | Test |
| FR-124-AC-2 | A removal affects only `platform/cloudflared` and its independently verified unreferenced owned credential object. Application ingress and intent remain. A same-name sentinel cluster stays unchanged. | Test |
| FR-124-AC-3 | An interruption after Helm removal leaves pending credential cleanup. Repeated down resumes it without touching other Secrets or absent Helm state. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
