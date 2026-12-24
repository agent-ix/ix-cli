---
id: IT-003
title: "Local cluster, deployment, identity and tunnel lifecycle"
type: IT
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-053"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: verifies
---

# Local cluster, deployment, identity and tunnel lifecycle

## Objective

Verify local operations across cluster, deployment planning and Helm, namespace credentials, scoped identity and tunnel recovery.

## Target Integration

The Rust binary, pinned baseline npm entrypoint, isolated kind cluster, Kubernetes API and test Helm charts, a fixture OCI registry/provider and a Cloudflare adapter fixture. Use a second empty context as a target-scope sentinel.

## Preconditions

Allocate a unique cluster name, temp kubeconfig and roots, synthetic registry and age/keyring data, and test charts with one umbrella, one source service and ordered dependencies. Install two fixture releases with the same name in different namespaces and leave one private as a routing sentinel.

## Inputs

Baseline-style site values and namespace overrides, deterministic rollout failures, a scoped operator role, an exposure intent fixture and cancellable confirmation input.

## Test Procedure

1. Run init with credential, namespace and tag options. Induce one failure after kind creation and retry. Issue a scoped kubeconfig.
   - IT-003-SC-01: Retry keeps the same cluster and converges missing resources. The operator role can administer the test identity but lacks cluster-wide access.
2. Request plan, diff and dry-run against the fixture catalog, including bad values and missing offline artifacts. Try to apply a plan after replacing its marketplace receipt. Apply the valid plan through `up`.
   - IT-003-SC-02: Nonmutating and invalid plans make zero mutating calls. A stale receipt fails before credential lookup and Helm. The valid plan honors values order and uses one umbrella release with per-workload observation.
3. Induce a single rollout failure and retry. Exercise refresh, status, list and halt through canonical routes and their shipped aliases.
   - IT-003-SC-03: Both outcomes report the correct changed and failed work. Retry retains successful releases and halt leaves the cluster available.
4. Seed a legacy exposure entry with the shared release name, then try automatic reconciliation. Explicitly bind and expose one target. Interrupt unexpose after Helm succeeds but before final intent persistence. Restart the tunnel and exercise the cluster-start reconciliation hook before any explicit retry.
   - IT-003-SC-04: The unbound legacy name exposes neither release. Explicit selection exposes only the chosen target. Restart confirms or resumes pending removal. The released hostname stays unexposed, the other namespace stays private, and LAN ingress keys and sibling installations remain unchanged.
5. Use the npm entrypoint to expose a fixture release without importing its intent into Rust. Attempt Rust unexpose using the shared config root without resolving the legacy entry. Then explicitly resolve the legacy entry to that release and retry Rust unexpose. Restart with npm `ix tunnel up` against the same root and target.
   - IT-003-SC-05: The first Rust attempt reports unresolved legacy intent with zero Helm mutations and leaves shared YAML unchanged. The retry clears the legacy key before Helm while preserving unrelated keys. The later npm restart issues no exposure for that release, and its hostname remains unexposed.
6. Stop and restart the cluster, decline teardown and then confirm teardown with the disposable target.
   - IT-003-SC-06: Stop/start preserves test data. Decline causes no deletion and confirmed teardown affects only the fixture cluster.

## Expected Results

External observed state determines recovery and limits effects to the requested cluster, release and identity scope. Every partial outcome reports completed and failed work and restart retains operator state.
