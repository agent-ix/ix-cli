---
id: FR-205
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

An `Active` record whose release values or served hosts differ shall be reported as `drifted`, with each expected host that is missing. If the release or its Ingress cannot be read or decoded, then the exposure shall be `unknown` with a stable reason.

The controller shall report the number of records that belong to another instance of the cluster. It shall not change them.

The status shall be successful only when the connector is ready and every reported exposure is active and proven. Otherwise the summary shall be a warning with the code `tunnel_not_ready` or `tunnel_exposure_unproven`. The text output and `--json` shall use one `TunnelStatus` type.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-205-AC-1 | Remove the Ingress of an active exposure. Status lists the exposure as `drifted` with the missing host and prints no success summary. | Test |
| FR-205-AC-2 | Return undecodable release values and an undecodable Ingress in turn. Each exposure is `unknown` with a distinct reason. | Test |
| FR-205-AC-3 | A record of a replaced cluster instance is counted and stays unchanged. | Test |
| FR-205-AC-4 | A ready connector with only proven exposures reports success in text and in JSON. | Test |

## Dependencies

- [FR-128](./FR-128-remove-tunnel-exposure-durably.md) owns pending removals.
