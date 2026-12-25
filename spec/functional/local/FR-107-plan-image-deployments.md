---
id: FR-107
title: "Resolve image deployment inputs"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-091"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-031"
    type: derives_from
---

# Resolve image deployment inputs

## Description

When the operator selects an image deployment, IX shall use the verified chart
package and preserve its release boundaries.

## Behavior

Bind chart bytes to the discovered OCI manifest and its Helm content layer, or
to the exact admitted marketplace chart artifact. Inspect the chart and its
bundled dependencies from those verified bytes. Use one local chart artifact
for preview and apply. Offline mode requires admitted local bytes as well as
valid metadata. A tag change or an unverified download cannot replace the
selected artifact.

An image service uses one Helm release and accepts a namespace override. An
image umbrella uses one Helm release in the chart-declared namespace or its
discovery fallback. Preserve its bundled dependencies and let Helm handle
their conditions and aliases. Preserve the legacy image umbrella options at
their observed scope. Tag filters narrow child reporting, and `--latest` can
update displayed child metadata. These options do not add, remove or upgrade
bundled dependencies. Plan safety and mandatory credential checks cover all
rendered consumers, including a child omitted from the progress report.

For a legacy image umbrella namespace override, keep the Helm release namespace
and requested child observation and credential namespace distinct. Confirm
each affected workload target against rendering before accepting the split.
Without an override, use the chart-declared namespace for both scopes. Derive
each observation from verified chart identity and rendered workload bindings and
limit active watchers to the configured bound.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-107-AC-1 | A service installs its verified local chart in the override namespace. An umbrella with two enabled child workloads and one disabled dependency invokes Helm once against its exact verified chart, applies credentials for enabled consumers, and emits the selected child observations with the configured watcher bound. No per-child Helm install occurs. | Test |
| FR-107-AC-2 | When the original pin is available after a tag is changed, IX uses the pinned bytes. When only the replacement is available, IX refuses the replacement and makes zero mutating calls. An offline miss makes zero remote calls. | Test |
| FR-107-AC-3 | An umbrella with `--latest` and a tag filter retains the selected umbrella bytes and installed children, while the report shows the selected child and distinguishes the advertised version from the bundled version. Hiding an enabled child cannot remove that child's required prerequisites. | Test |
| FR-107-AC-4 | With release namespace `apps` and explicit child namespace `preview`, an umbrella whose affected workloads render in `preview` keeps the Helm release in `apps` and binds observation and credentials to `preview`. When those workloads render in `apps`, the same request fails with a namespace conflict before credential materialization or Helm mutation. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [GHCR metadata and chart pins](./FR-091-ghcr-deployable-discovery.md)
- [Umbrella Helm release behavior](./FR-031-umbrella-install.md)
