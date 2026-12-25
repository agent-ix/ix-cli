---
id: FR-055
title: "Local identity and ingress reconciliation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-044"
    type: requires
---

## Description

Local identity and tunnel controllers shall apply narrowly scoped changes against the selected cluster, with explicit intent and observable recovery after a partial operation.

## Behavior

Local identity administration resolves cluster, tenant and operation-scoped access before issuing API or pod execution calls. Preserve admin seed/reset, invites and uninvites, users, password rotate/reset, tenant selection, operator kubeconfig and email, social, registration and reset-policy configuration. Bootstrap uses elevated access only on its documented route. Normal administration uses the issued role. Credential bytes remain out of process arguments and diagnostics. Explicit one-time invitation or reset results follow their own existing delivery contract. Persist kubeconfig atomically at the requested destination with owner-only permissions. Respect the shipped command inventory and the parity record's spec-only classifications, including kubeconfig rotate.

LAN suffixes and tunnel routing use different projections. Rust stores each `ExposureIntent` in an owner-only, versioned tunnel-state record under the selected IX root. Its key is the full `ReleaseKey`: canonical verified cluster identity, exact Kubernetes namespace and Helm release name. Resolve that identity before planning, writing or applying tunnel overlays. Link context aliases to the same verified cluster and distinguish separate clusters. Keep legacy `tunnel.exposed` YAML readable as import data. A name-only entry confers no automatic exposure permission. When its full identity is unbound or ambiguous, show the legacy name and require an explicit selection of the cluster and namespace to adopt it. The selection can bind one target only. Install, restart and deployment reconcile only intent bound to their exact target, including when two clusters or namespaces contain the same name.

Expose persists active intent after successful Helm mutation. Before any Rust unexpose sends a Helm mutation, check shared `tunnel.exposed` for the selected release name under the compatible config lock, including entries never adopted into Rust state. If the entry has no verified binding to this release key, refuse before Helm and identify the unresolved legacy name and the required cluster and namespace selection. An operator can explicitly resolve that entry to the selected target for removal even when it was never adopted as active Rust intent. A binding to a different target cannot authorize clearing the entry. Re-read the entry under the lock and refuse if it changed after resolution.

Once the name-only entry is absent or matched to the selected release key, durably replace any active Rust intent with a removal marker for that exact release. Clear the matching legacy entry under the compatible config lock before Helm. If either state write fails, return the pending or refused disposition before invoking Helm. Subsequent npm reconciliation reads the cleared legacy YAML. Serialize Rust state transitions and reconcile against the same per-release operation guard. Keep the marker until Helm observation confirms that the hostname is absent, then atomically replace it with absent intent. If cleanup or final persistence fails, report the release and pending removal. During restart, `tunnel up`, the cluster-start hook and deployment reconciliation honor the marker first. Retry applies the same legacy-entry check before Helm. A new explicit expose can supersede removal after validating the same target.

Preserve domain, status, first-run prompt and noninteractive refusal, missing-release skip behavior and token source rules. A standalone reconcile reports actual failed releases as non-success while the optional cluster-start hook reports a warning.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-055-AC-1 | Operator kubeconfig invokes an allowed admin operation and cannot invoke a cluster-wide operation. A wrong tenant or under-scoped request performs no unauthorized mutation. Bootstrap and recovery use their explicit privilege path. | e2e-testing |
| FR-055-AC-2 | Identity fixtures preserve scoped create, invite, revoke, reset, rotate and configuration behavior. Secrets are absent from process arguments and diagnostics and kubeconfig output retains owner-only permissions. | bdd-spec-by-example |
| FR-055-AC-3 | With two same-name releases in distinct namespaces or clusters, automatic reconciliation skips an unbound legacy entry. Explicit selection binds only the full selected release key. Restart and deployment reconcile the selected release while leaving the other release private and preserving LAN suffixes and sibling subchart settings. | bdd-spec-by-example |
| FR-055-AC-4 | After Helm completes unexpose, fail before final persistence and restart before any explicit retry. The hostname remains unexposed and reconciliation completes or retains pending removal. A failed expose records no active intent. Missing noninteractive credentials cause refusal before a prompt or installation. | fault-injection |
| FR-055-AC-5 | Given an npm-created name-only exposure absent from Rust state, Rust unexpose without explicit legacy scope resolution refuses before Helm and leaves shared YAML unchanged. After explicit resolution to the selected release, Rust clears the legacy entry before Helm. A subsequent npm tunnel restart leaves the hostname unexposed. | bdd-spec-by-example |
| FR-055-AC-6 | Native `ix local init` deploys the dedicated `auth/identity` release after the default releases are healthy, seeds the administrator only after that deployment is healthy and prints the scoped-kubeconfig handoff. After identity commits but Secret publication fails, the result reports administrator recovery and a retry does not implicitly reset the administrator. | fault-injection |
| FR-055-AC-7 | Native `ix local cluster start` with `tunnel.autoStart` enabled and a ready target reconciles the intent bound to that target once through the tunnel provider. A missing noninteractive credential skips reconciliation and a reconciliation error reports a warning. Both leave the start result successful. | bdd-spec-by-example |

[AGE-2353](https://linear.app/agent-ix/issue/AGE-2353) owns FR-055-AC-6 and stays open until it holds in the native route. It composes the seed with the `auth/identity` release that the live provider from [AGE-2352](https://linear.app/agent-ix/issue/AGE-2352) reconciles. [AGE-2354](https://linear.app/agent-ix/issue/AGE-2354) owns FR-055-AC-7. [FR-129](./FR-129-reconcile-tunnel-on-restart-and-deploy.md) defines the hook. While the distribution lacks the admissions in [FR-123](./FR-123-reconcile-cloudflared-workload.md), an enabled automatic start reports their typed refusal as the warning in [FR-068-AC-5](./FR-068-cluster-node-power.md).

## Dependencies

- [Ingress](./FR-037-multi-host-ingress-config.md), [Cloudflare exposure](./FR-038-cloudflare-tunnel-exposure.md)
- [Local identity requirements](./index.md), [operator kubeconfig](./FR-044-auth-kubeconfig-issue.md)
