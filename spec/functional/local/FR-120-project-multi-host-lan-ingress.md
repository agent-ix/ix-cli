---
id: FR-120
title: "Project multi-host LAN ingress and wildcard trust"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-037"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-010"
    type: satisfies
---
# FR-120: Project multi-host LAN ingress and wildcard trust

## Description

When a local environment resolves ingress, the deployment controller SHALL bind one validated ordered LAN domain set to deployment and certificate reconciliation.

## Behavior

The existing settings and environment precedence resolve the primary suffix and ordered extras. The singular legacy environment override takes precedence over the plural override, the persisted list and the default. Keep `publicBaseUrl` independent and validate the external enablement and suffix together. Pass the primary suffix through `global.internalBaseDomain` and additional suffixes through `global.extraBaseDomains`. Only services with `ingress.exposeExtraHosts` enabled receive extra generated LAN hosts. Tunnel settings confer no LAN opt-in. One shared projection of the resolved settings supplies these chart values to every deployment route.

Use the same captured suffix set for the existing wildcard certificate controller and DNS guidance. Before a native image or source `up`, invoke the existing conditional refresh under the verified target. For `up`, first hold the deployment guard and complete read-only render, provider admission and revision checks, and required credential availability. Run the refresh through that guard and its exact context before the first deployment effect; refusal or missing credentials before then causes no implicit certificate effect. Report refresh failure as a warning and preserve the deployment route's existing outcome policy. An interruption ends the invocation. The explicit certificate route keeps its own failure result.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-120-AC-1 | A valid persisted list, plural override and singular override resolve in documented order. An invalid suffix or inconsistent external settings issues zero deployment writes. | Test |
| FR-120-AC-2 | Rendered fixture workloads keep their canonical names. Only opted-in services add LAN suffixes. A tunnel overlay and the public base URL leave LAN fan-out unchanged. | Test |
| FR-120-AC-3 | A covered certificate causes zero writes. Missing SANs reconcile both leaves through the held deployment guard and its exact context after read-only admission and credential checks. A guard, render, admission, revision or credential refusal before refresh causes zero certificate writes. A failed automatic check warns without changing the deployment outcome policy, and the explicit refresh still reports failure. | Test |

## Dependencies

- [FR-037](./FR-037-multi-host-ingress-config.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
