---
id: FR-129
title: "Reconcile tunnel intent during restart and deployment"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: requires
---
# FR-129: Reconcile tunnel intent during restart and deployment

## Description

When tunnel up, a cluster-start hook or an admitted local deployment reconciles exposure, the controller SHALL apply only verified per-release intent for the bound target.

## Behavior

Use the same overlay planner, state boundaries and per-release guard as explicit commands. Process removal markers before considering active exposure. Observe the selected release and skip confirmed absence without replacing the intent. A plan with an unknown, incompatible or foreign key refuses or reports a skip with no provider effect. Deploying an already exposed release uses its current typed intent, and explicit `local up --expose` follows the existing single selected image-mode path only after successful deployment.

Invoke the `TunnelHook` only after verified API readiness and only when `tunnel.autoStart` is enabled. The hook resolves credentials silently and turns tunnel failures into a warning without changing successful cluster-start status. Standalone up returns nonzero for actual failed reconciliation. Use the host's terminal renderer and safe error codes. Cloudflare and registry credentials are confined to declared secret custody and protected transport. Keep their values out of local provider argv and environment additions, Helm release data, state records, traces and diagnostics.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-129-AC-1 | Disabled auto-start makes zero tunnel calls. Enabled auto-start after ready is silent on credentials and emits a warning when setup or reconciliation fails. | Test |
| FR-129-AC-2 | Explicit up reports missing release as skipped and actual failed release reconciliation as nonzero. A healthy matching release causes zero repeated Helm writes. | Test |
| FR-129-AC-3 | A restart or deployment honors a prior removal marker, preserves other releases and checks the actual applied projection. Fixture sentinels are absent from argv, logs, state records and all UI sinks. | Test |

## Dependencies

- [FR-055](./FR-055-identity-and-tunnel-reconciliation.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
