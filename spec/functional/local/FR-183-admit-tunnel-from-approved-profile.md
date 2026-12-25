---
id: FR-183
title: "Admit tunnel changes from an approved routing profile"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-123"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-127"
    type: requires
---
# FR-183: Admit tunnel changes from an approved routing profile

## Description

When a tunnel operation needs an admission, the production authority SHALL grant it only from the operator's routing profile and digest-verified chart packages.

## Behavior

The operator approves tunnel routing by placing the profile at `tunnel/routing-profile.yaml` under the IX user root. IX reads this file and never creates or changes it. The project settings layer cannot supply it. The file must be a regular file with owner-only access. A missing, unsafe, oversized, malformed or unsupported profile admits nothing. The profile holds no credential.

| Field | Meaning |
|---|---|
| `version` | Format version, `1` |
| `connector` | Organization, repository, version tag and OCI manifest digest of the approved `cloudflared` chart |
| `edge.hosts` | `exact`. The operator states that Cloudflare publishes only the listed hosts and no wildcard |
| `edge.host_header` | `unchanged`. The operator states that Cloudflare forwards the incoming `Host` |
| `routes` | At least one public host with the kind cluster, namespace, release and optional umbrella entry that serves it |

Each host is a complete DNS name and appears once. Unknown fields refuse the whole profile. IX cannot observe the Cloudflare configuration, so `edge` is the operator's statement and not a verified fact.

The connector chart comes from the local chart store when it holds the pinned bytes. Otherwise fetch the pinned digest with the registry credential. In both cases the manifest, the chart archive and the chart's own name and version must match the pin. FR-123 then checks what the chart renders.

A route is admitted only when its host, cluster name, namespace, release and entry equal one profile route. The admission carries a digest of the profile bytes as its revision, and each admission reads the file again. The connector forwards the hosts of the selected cluster's routes. A cluster without a route admits no connector start.

An installed chart is admitted from the local chart store without the profile, so that a proven route can still be removed. Exactly one stored package must have the installed name and version. Its manifest and archive digests must match. An app chart must declare its entry. A chart without a stored package is refused, as are two different packages with the same name and version.

A name and version do not prove where a release came from, because a source checkout can carry both. Before IX uses the stored package for a release, a Helm upgrade to that package with the installed values, as a dry run on the cluster, must therefore produce exactly the installed manifest. A release that was built from source, from a module or from other chart content is refused before any write. So is a chart that renders different objects each time, because its origin cannot be proven.

Kubernetes offers no exclusion of new Secret consumers, so the authority refuses that request and FR-124 keeps the credential.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-183-AC-1 | A missing profile, group-readable file, unknown field, unsupported version, wildcard host, repeated host, empty route list and foreign connector chart each refuse with zero writes. The diagnostic names the profile path. | Test |
| FR-183-AC-2 | A stored connector package that matches the pin is used without a registry credential. A missing or altered package needs the registry. A package whose own name or version differs from the pin is refused. | Test |
| FR-183-AC-3 | A route that differs from the profile in host, cluster, namespace, release or entry is refused with zero route writes. An edited profile yields another revision. | Test |
| FR-183-AC-4 | A service and an umbrella with a declared entry are admitted from their stored package. An app chart without an entry, an absent package, altered bytes and two different packages of the same version are refused. A release whose installed manifest differs from the dry run of its stored package is refused with zero writes, both to expose and to unexpose. | Test |
| FR-183-AC-5 | On the synthetic cluster, an approved profile starts the connector with exactly the hosts of that cluster, exposes an approved release and reports the start as complete. After the profile is removed, unexpose still withdraws the route. | Test |

## Dependencies

- [FR-107](./FR-107-plan-image-deployments.md) defines the local chart store.
- [FR-123](./FR-123-reconcile-cloudflared-workload.md) defines the connector contract.
- [FR-127](./FR-127-apply-verified-exposure.md) defines route admission.
