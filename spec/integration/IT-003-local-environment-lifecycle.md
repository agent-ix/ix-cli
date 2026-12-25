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
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-066"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-067"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-068"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-069"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-070"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-071"
    type: verifies
---

# Local cluster, deployment, identity and tunnel lifecycle

## Objective

Verify local operations across cluster, deployment planning and Helm, namespace credentials, scoped identity and tunnel recovery.

## Target Integration

Run the Rust binary and pinned npm entrypoint against real kind, Docker, kubeconfig files, Kubernetes, cert-manager, Helm and a fixture OCI registry. Use the existing Cloudflare adapter fixture for the external Cloudflare service. It lets the test exercise selected release and hostname reconciliation without changing a public tunnel. Keep a second kind cluster as a target-scope sentinel.

[AGE-2360](https://linear.app/agent-ix/issue/AGE-2360) owns the live run after [AGE-2351](https://linear.app/agent-ix/issue/AGE-2351), [AGE-2352](https://linear.app/agent-ix/issue/AGE-2352), [AGE-2353](https://linear.app/agent-ix/issue/AGE-2353) and [AGE-2354](https://linear.app/agent-ix/issue/AGE-2354) compose the native routes. Synthetic provider tests in those tickets and in [AGE-2349](https://linear.app/agent-ix/issue/AGE-2349) do not satisfy a scenario here.

## Preconditions

Allocate unique kind names, temporary kubeconfig and IX roots, an isolated writable backend for the synthetic registry credential and a separate shared-age read-only fixture. Start the sentinel cluster with no host ingress port mappings so the target can use the shipped mappings. Confirm the sentinel API responds and give it a distinct node and resource marker. Prepare fixture charts with one umbrella, one source service, ordered dependencies and an annotated default namespace. Prepare a target bind directory and a release that writes a marker to a PVC.

Use the fixture's provider deadlines and an outer 12-minute deadline per init invocation. Bound non-init commands by their documented wait deadlines and the fixture provider deadline. Trigger write interruptions at the planned boundary after observing the preceding real provider result. Check provider inventory, node/container IDs, Kubernetes objects and Helm release revisions outside the invoking CLI to establish actual state.

## Inputs

Use baseline-style site values and up-route namespace overrides, two LAN suffixes, known wildcard coverage and a stale leaf, deterministic rollout failures, a scoped operator role, an exposure intent fixture and PTY confirmation input. Set the sentinel as kubeconfig current context before each cluster route following init.

## Test Procedure

1. Run init with a fresh masked fixture credential, a mount override and include/exclude tags. Interrupt one run after real kind creation and before infrastructure apply, then retry. Issue a scoped kubeconfig.
   - IT-003-SC-01: Retry keeps the same node/container IDs and mount mapping, converges infrastructure and releases only in their resolved namespaces and completes the dedicated administrator bootstrap after identity is healthy. The scoped role can administer test identity but is denied a cluster-wide operation. The installed bootstrap role lets only `auth/identity` delete only `system/admin-bootstrap`, and the `system` deny-ingress policy is present. DNS guidance names the observed node address, and host DNS files and trust stores are unchanged. The sentinel remains intact and its kubeconfig entries are retained.
2. Request plan, diff and dry-run against the fixture catalog, including bad values and missing offline artifacts. Try to apply a plan after replacing its marketplace receipt. Apply the valid plan through `up`.
   - IT-003-SC-02: Nonmutating and invalid plans make zero mutating calls. A stale receipt fails before credential lookup and Helm. The valid plan honors values order and uses one umbrella release with per-workload observation.
3. Induce a single rollout failure and retry. Exercise refresh, status, list and halt through canonical routes and their shipped aliases.
   - IT-003-SC-03: Both outcomes report the correct changed and failed work. Retry retains successful releases and halt leaves the cluster available.
4. Install two same-name fixture releases into different namespaces and leave one private as a routing sentinel. Seed a legacy exposure entry with the shared release name, then try automatic reconciliation. Explicitly bind and expose one target. Interrupt unexpose after Helm succeeds but before final intent persistence. Restart the tunnel and exercise the cluster-start reconciliation hook before any explicit retry.
   - IT-003-SC-04: The unbound legacy name exposes neither release. Explicit selection exposes only the chosen target. Restart confirms or resumes pending removal. The released hostname stays unexposed, the other namespace stays private, and LAN ingress keys and sibling installations remain unchanged.
5. Use the npm entrypoint to expose a fixture release without importing its intent into Rust. Attempt Rust unexpose using the shared config root without resolving the legacy entry. Then explicitly resolve the legacy entry to that release and retry Rust unexpose. Restart with npm `ix tunnel up` against the same root and target.
   - IT-003-SC-05: The first Rust attempt reports unresolved legacy intent with zero Helm mutations and leaves shared YAML unchanged. The retry clears the legacy key before Helm while preserving unrelated keys. The later npm restart issues no exposure for that release, and its hostname remains unexposed.
6. Confirm the target PVC marker is readable. While the sentinel is the current context, stop the running target, then stop it again while every member is stopped. Start the stopped target, then start it again while every member is running. Inject an optional tunnel-hook error after the target API becomes ready on each start. Read the PVC marker, release revisions and ingress configuration after the last start. Run both read-only status routes. From a copy of the kubeconfig, replace the canonical target context's endpoint and trust with the sentinel's and repeat the status call.
   - IT-003-SC-06: The second stop and the second start change no member and report every member in the requested state. The repeated stops and starts preserve node identities, PVC data, release revisions and ingress configuration. The tunnel hook reports a warning without failing a successful start. Both status routes report the target node and pod data with zero mutations. The substituted context is refused.
7. Extend the LAN suffix list, apply the first Certificate through refresh and interrupt before applying the second. Rerun with `--if-needed`, then rerun again once both issued leaves cover the new suffixes.
   - IT-003-SC-07: The interrupted operation reports partial or unknown completion. Retry observes both Certificates and verifies actual wildcard SANs in both issued Secrets, even if the pre-change Ready condition remains visible. The final repeat makes zero Certificate writes. Target CA data, ingress settings, host trust and sentinel state are unchanged.
8. Decline teardown, cancel at the name prompt and supply a wrong-cased name in separate PTY runs. Exercise failed kind discovery using an unavailable fixture provider endpoint. Restore the bound provider, delete the target with `--yes` and repeat.
   - IT-003-SC-08: Decline and cancellation return 0, while mismatch and unavailable discovery return nonzero. They cause zero deletion calls. The bypass deletes exactly one cluster and retry reports absence without another delete. The sentinel remains reachable and the target's host bind marker survives.
9. Run init with `--reconfigure-credentials` against the shared-age fixture, and offline init with a required artifact deliberately missing from the fixture. Run a separate eligible init with `--skip-auth` and defaults that select `auth`.
   - IT-003-SC-09: Shared-age mutation and missing offline prerequisites are refused before cluster mutation. The offline run makes zero remote calls. The skip-auth run deploys the normal selected `auth` release and makes zero administrator seed calls or writes to the bootstrap Secret.

## Expected Results

External observed state determines recovery and limits effects to the requested cluster, release and identity scope. Partial outcomes identify completed, failed, skipped and unknown effects as applicable. Retry preserves live completed work and reconciles the remaining resources. The sentinel remains reachable with its original markers in every scenario.
