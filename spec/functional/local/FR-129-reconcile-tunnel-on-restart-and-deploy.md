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

Use the same overlay planner, state boundaries and per-release guard as explicit commands. Admit the chart and credentials first, then process removal markers, then start the connector, then consider active exposure. Exposure is reconciled only after the connector is ready. Observe pending application without route writes. Observe the selected release and skip confirmed absence without replacing the intent. A plan with an unknown, incompatible or foreign key refuses or reports a skip with no provider effect. Deploying an already exposed release uses its current typed intent, and explicit `local up --expose` exposes the named image-mode releases only after successful deployment. [FR-162](./FR-162-present-local-operations.md) defines that flag.

Require the current `RoutingAdmission` for concrete derived and explicit hosts in `tunnel up`, the cluster-start hook and every local deployment projection. Missing, revoked, changed or out-of-scope admission preserves existing active intent and recorded projection and reports the independently observed route outcome. Refuse a deployment that would make an unadmitted route mutation before calling Helm for that release. Before Helm, a deployment asks the tunnel controller for the release's exposure values. A removal marker yields none, a pending application refuses, and a changed projection is recorded as pending. After Helm, the deployment asks the controller to confirm the observed projection.

Plan, diff and dry-run ask the controller for the same values and compare with them, so that an exposed release is not reported as changed only because its route is recorded outside the chart values. They mark each release that carries such values, record nothing and refuse what the deployment would refuse.

Invoke the `TunnelHook` only after verified API readiness and only when `tunnel.autoStart` is enabled. The hook resolves credentials silently and turns tunnel failures into a warning without changing successful cluster-start status. Standalone up returns nonzero for actual failed reconciliation, for a refused admission and for an unresolved pending application or removal. An unresolved legacy entry and an absent release are skipped. Use the host's terminal renderer and safe error codes. Cloudflare and registry credentials are confined to declared secret custody and protected transport. Keep their values out of local provider argv and environment additions, Helm release data, state records, traces and diagnostics.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-129-AC-1 | Disabled auto-start makes zero tunnel calls. Enabled auto-start after ready is silent on credentials and emits a warning when setup or reconciliation fails. | Test |
| FR-129-AC-2 | Explicit up reports missing release as skipped and actual failed release reconciliation as nonzero. A healthy matching release causes zero repeated Helm writes. | Test |
| FR-129-AC-3 | A restart or deployment honors a prior removal marker, preserves other releases and checks the actual applied projection. Fixture sentinels are absent from argv, logs, state records and all UI sinks. | Test |
| FR-129-AC-4 | A syntactically valid out-of-profile derived hostname after a domain change causes zero route writes through standalone up, cluster-start and deployment. A changed or unavailable profile produces the same result. Each path preserves active intent and the applied projection. | Test |
| FR-129-AC-5 | Plan, diff and dry-run of an exposed release carry the values that its deployment would send and mark the release. The tunnel state is byte-identical afterwards, no value is printed, and a pending or unadmitted route is refused. | Test |

## Dependencies

- [FR-055](./FR-055-identity-and-tunnel-reconciliation.md) supplies the existing local contract.
- [FR-127](./FR-127-apply-verified-exposure.md) defines route admission and pending application evidence.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
