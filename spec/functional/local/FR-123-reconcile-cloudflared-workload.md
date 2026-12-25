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

Bind the installed release or admitted chart receipt and the selected Kubernetes context before writes. Verify chart support for the required in-cluster credential Secret reference and routing contract. Refuse unknown or incompatible releases before mutating resources. Render the admitted chart with only the Secret reference in its values and require one `cloudflared` Deployment that reads `TUNNEL_TOKEN` from that reference, and no rendered Secret. A chart that needs a literal token fails this check.

Bind an exact Secret reference through typed stdin-based API writes, and pass that reference to Helm. The native Secret carries the IX manager label and the connector release annotation. Both marks are required before IX reuses, replaces or removes it. When the resolved token differs from the published one, replace the Secret with its observed resource version as a precondition and restart the connector Deployment. Creating a missing Secret while the Deployment exists restarts it too, because its pods hold the earlier token. Wait within the documented ten-minute rollout budget and distinguish ready, failed and outcome-unknown. Retry observes release, credential binding and rollout before deciding which operation is needed. Do not take ownership of an unrelated object.

The production distribution holds no admitted connector chart, installed-chart source or routing profile. Native `ix tunnel up`, `ix tunnel expose`, route removal and automatic start therefore refuse with a typed diagnostic until a verified provider supplies those admissions. `ix tunnel domain`, `ix tunnel status` and `ix tunnel down` need none of them.

The Cloudflare management account, edge DNS and remote tunnel configuration remain operator-managed. A ready Kubernetes workload reports workload readiness only.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-123-AC-1 | Missing or incompatible artifacts and a conflicting preexisting Secret or workload cause zero writes. | Test |
| FR-123-AC-2 | A verified compatible fixture receives only its own bound release and credential reference. A matching ready installation is retained on retry. | Test |
| FR-123-AC-3 | A failure after Secret publication or an unknown rollout reports its last confirmed stage. Retry observes the same target and reconciles only missing work. Successful workload readiness does not claim remote edge connectivity. | Test |
| FR-123-AC-4 | In the production distribution, `ix tunnel up` and `ix tunnel expose` refuse without a prompt, a Helm write, a Kubernetes write or a state write. The diagnostic names the absent Secret-reference chart or routing profile. | Test |
| FR-123-AC-5 | A chart that renders a literal-token Secret or omits the Secret reference is refused before the credential Secret is written. | Test |
| FR-123-AC-6 | A changed token replaces only the native Secret under its observed version and restarts the connector once. A Secret that was deleted and is created again also restarts a running connector once. The token is absent from Helm arguments and values. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
