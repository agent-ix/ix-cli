---
id: FR-091
title: "Discover and cache GHCR chart metadata"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-034"
    type: derives_from
---

# Discover and cache GHCR chart metadata

## Description

When a local command requests chart discovery, IX shall return the chart
metadata published by GHCR for the selected organization.

## Behavior

Enumerate nested organization container packages through the GitHub Packages
API. Select the highest SemVer tag, accepting a leading `v`. Interpret
Helm's registry build metadata separator `_` as the SemVer separator `+`
for comparison and preserve the exact registry tag in the pin. Break
equal-precedence ties by the first encountered tag. When there is no SemVer
tag, keep the first valid registry tag. Probe the selected package version
by its recorded SHA-256 manifest digest and match the response bytes to it.
Accept annotated Helm manifests with the Helm configuration media type and
at least one layer of media type
`application/vnd.cncf.helm.chart.content.v1.tar+gzip`. If a manifest
declares Helm configuration and an `app` or `service` role in
`org.agent-ix.deployable` but lacks the chart content layer, then IX shall
return `discovery_metadata_invalid`. Preserve the full GHCR repository identity, selected tag and
digest, role, title, category, source, deduplicated comma-separated tags
and the app entry. Trim the namespace annotation and default an omitted or
blank namespace to `apps`. A nonempty namespace must be a Kubernetes DNS
label. Reject an invalid identity or annotation rather than rewriting it.

Only a live discovery obtains the built-in registry credential from the
host for the selected organization. Send the GitHub token as Bearer
authorization to the GitHub Packages API and as Basic authorization to
the GHCR token endpoint. Send only the package-scoped registry token to
the corresponding GHCR manifest endpoint. Use HTTPS without redirects,
bounded request time and response sizes. Bound package and version
enumeration to ten pages of 100 records each and report an exceeded bound
as a failure. Refuse authentication, transport or malformed metadata
failures without publishing a partial replacement. Ordinary non-chart,
unannotated and untagged packages are omitted. Diagnostics and metadata
snapshots carry no credential values.

The native cache is a versioned metadata snapshot per organization in the
selected IX cache directory. Read a snapshot less than 3,600 seconds old
in ordinary mode. A forced refresh always fetches and atomically replaces
the snapshot on success. Offline discovery reads a valid matching snapshot
regardless of age, returning a typed cache miss for an absent snapshot and a
typed cache error for an invalid snapshot. A future fetch timestamp makes
metadata invalid. Ordinary discovery may replace an invalid snapshot after
a successful fetch. Refresh compares the old and new snapshots by full
repository identity and reports new charts and changed tag or digest.
Discovery and cache provenance confer no verified-artifact or deployment
authority.

The cache directory lies under the IX root, which also holds the credential
stores, and those refuse a root that others can write. Create each missing
directory with mode `0700` under any umask, for metadata snapshots and for the
stored chart packages of [FR-107](./FR-107-plan-image-deployments.md). Never
change the mode of an existing directory.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-091-AC-1 | A fixture with nested Helm and container packages yields only annotated app and service charts. The rows preserve the full reference and annotations, including the exact selected tag and digest. A Helm build metadata tag outranks a lower release while retaining its original registry spelling. The non-SemVer fallback and namespace default succeed. Invalid namespaces, manifest digest mismatches and annotated Helm manifests without a chart content layer return `discovery_metadata_invalid`. | Test |
| FR-091-AC-2 | A live fixture exercises package pagination and package-scoped manifest reads. Credentials reach only the specified endpoints, HTTP failures disclose no credential, and a redirect triggers no next request. | Test |
| FR-091-AC-3 | A synthetic clock verifies reuse before 3,600 seconds, fresh discovery at the boundary and forced refresh, and zero reads from the source port for offline hits, invalid caches and misses. One organization cannot read another's snapshot, and a failed refresh leaves the last snapshot readable. | Test |
| FR-091-AC-4 | The refresh diff distinguishes same-named charts from different repositories. A forced cache refresh with the same tag and a different digest returns the old and new exact chart pins. | Test |
| FR-091-AC-5 | Under umask `0002`, publishing a snapshot and a chart package below an absent root creates the root and every directory below it with mode `0700`. The same calls below an existing `0775` root succeed and leave its mode unchanged. | Test |

## Dependencies

- [Deployment planning](./FR-054-deployment-planning-and-recovery.md)
- [Per-chart refresh results](./FR-034-refresh-changed-output.md)
- [Helm OCI tags and chart manifest](https://helm.sh/docs/v3/topics/registries/)
