---
id: FR-212
title: "Report recorded exposures that are not proven"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-125"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-126"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-004"
    type: references
---

# Report recorded exposures that are not proven

## Description

When the operator asks for tunnel status, the controller shall report every exposure record of the selected cluster, including one whose hosts are not served.

## Behavior

If the release values or served hosts of an `Active` record differ, then the controller shall report `drifted` with each missing host. If the release or its Ingress cannot be read or decoded, then the exposure shall be `unknown` with a stable reason.

The controller shall report the number of records that belong to another instance of the cluster. It shall not change them.

The status shall be successful only when the connector is ready and every reported exposure is active and proven. Otherwise the summary shall be a warning with the code `tunnel_not_ready` or `tunnel_exposure_unproven`. The text output and `--json` shall use one `TunnelStatus` type. The controller shall follow the exit rule of [FR-209](./FR-209-report-cluster-state.md): it exits 1 only when a read failed, so an `unknown` exposure exits 1 and a drifted or pending one exits 0 with the warning.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-212-AC-1 | Remove the Ingress of an active exposure. Status lists the exposure as `drifted` with the missing host. It also lists a pending exposure. Neither prints a success summary, and both exit 0. | Test |
| FR-212-AC-2 | Return undecodable release values and an undecodable Ingress in turn. Each exposure is `unknown` with a distinct reason, and status exits 1. | Test |
| FR-212-AC-3 | A record of a replaced cluster instance is counted and stays unchanged. | Test |
| FR-212-AC-4 | A ready connector with only proven exposures reports success in text and in JSON. | Test |

## Dependencies

- [FR-128](./FR-128-remove-tunnel-exposure-durably.md) owns pending removals.
