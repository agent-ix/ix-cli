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

An operator may select a chart as `oci://ghcr.io/<organization>/<repository>`.
When remote reads are permitted, resolve that exact public repository
anonymously, record the resolved pin and keep its digest-verified manifest and
chart archive in the local chart store. Offline selection of the same reference
uses the recorded pin and stored bytes. A short release name selects from the
cached organization catalog, and its exact pinned bytes may be read
anonymously. A preview never looks up a registry credential, so a private chart
without stored bytes returns the registry's typed access refusal. Send the
anonymous pull token only to the registry. A chart blob redirect is followed
once, without that token, and only to the registry's fixed blob origin.

A live deployment reads the exact pinned bytes of a cataloged chart anonymously
first. When the registry refuses that read, look up the host credential and read
the same pin with a repository-scoped token. Another failure looks up no
credential. An explicit `oci://` selection is resolved anonymously. If the registry
refuses that access, or an offline selection has no recorded pin, and the cached
organization catalog has the same organization and repository, then select the
cataloged pin and read it as its short name does. Without such a chart, the
selection keeps the refusal and looks up no credential.

An image service uses one Helm release and accepts a namespace override. An
image umbrella uses one Helm release in the chart-declared namespace or its
discovery fallback. Preserve its bundled dependencies and let Helm handle
their conditions and aliases. Preserve the legacy image umbrella options at
their observed scope. Tag filters narrow child reporting, and `--latest` can
update displayed child metadata. These options do not add, remove or upgrade
bundled dependencies. Plan safety and mandatory credential checks cover all
rendered consumers, including a child omitted from the progress report.
A bundled child is enabled when the rendered chart contains an object from it.
Child rows and bundled credential contracts of a disabled child are excluded. A
contract whose chart is absent from the umbrella's dependencies is refused.

For a legacy image umbrella namespace override, keep the Helm release namespace
and requested child observation and credential namespace distinct. Confirm
each affected workload target against rendering before accepting the split.
Without an override, use the chart-declared namespace for both scopes. Derive
each observation from verified chart identity and rendered workload bindings.
Observe workloads concurrently and limit active watchers to the bound that the
host reads from `concurrency.kubectlWatch`. A slow workload does not delay its
siblings while a watcher is free. The live provider passes that configured value.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-107-AC-1 | A service installs its verified local chart in the override namespace. An umbrella with two enabled child workloads and one disabled dependency invokes Helm once against its exact verified chart, applies credentials for enabled consumers, and emits the selected child observations with the configured watcher bound. No per-child Helm install occurs. | Test |
| FR-107-AC-2 | When the original pin is available after a tag is changed, IX uses the pinned bytes. When only the replacement is available, IX refuses the replacement and makes zero mutating calls. An offline miss makes zero remote calls. | Test |
| FR-107-AC-3 | An umbrella with `--latest` and a tag filter retains the selected umbrella bytes and installed children, while the report shows the selected child and distinguishes the advertised version from the bundled version. Hiding an enabled child cannot remove that child's required prerequisites. | Test |
| FR-107-AC-4 | With release namespace `apps` and explicit child namespace `preview`, an umbrella whose affected workloads render in `preview` keeps the Helm release in `apps` and binds observation and credentials to `preview`. When those workloads render in `apps`, the same request fails with a namespace conflict before credential materialization or Helm mutation. | Test |
| FR-107-AC-5 | An anonymous selection makes zero credential lookups. The pull token reaches only the registry. A blob redirect to the registry's fixed blob origin is followed once without the token, and any other or second redirect is refused. | Test |
| FR-107-AC-6 | A live read of a public pinned chart makes zero credential lookups. After an anonymous refusal the same pin is read with one lookup, the credential reaches only the registry token endpoint, and the scoped token reaches only the registry. A transport failure makes zero lookups. | Test |
| FR-107-AC-7 | An `oci://` selection of a cataloged chart whose repository refuses anonymous access deploys the cataloged pin, also offline from stored bytes. The same refusal for a repository that the catalog does not have, and a transport failure for a cataloged one, are returned unchanged. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [GHCR metadata and chart pins](./FR-091-ghcr-deployable-discovery.md)
- [Umbrella Helm release behavior](./FR-031-umbrella-install.md)
