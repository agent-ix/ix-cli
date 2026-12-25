---
id: FR-092
title: "Select discovered servers by provider identity"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: requires
---

# Select discovered servers by provider identity

## Description

When IX discovers a server, IX shall preserve its source identity through
selection and require admission and current activation for marketplace use.

## Behavior

Marketplace discovery reads named server declarations from the registered
catalog snapshots and carries their source, module, version, contribution
key and snapshot provenance. Discovery uses the catalog's existing cache and
offline policy. Release entries without a named server provide no named
server offer. Offers describe advertised contributions and supply no
namespace, chart, verified artifact or activation.

The normalized deployable model carries common deployment metadata, role,
namespace and a provider-specific immutable origin. A GHCR origin pins a
repository, tag and manifest digest. A marketplace origin carries the
catalog source, exact verified artifact including platform and digest,
typed server contribution, and installation scope. On an explicit request
for a marketplace server, IX shall receive the runtime definition and the
matching current receipt lease from the host activation provider. Check the
returned scope, source, module, version and contribution against the
request before using the definition. Keep the opaque lease with the
normalized deployable. Existing authorization rules at apply still govern
operation start. Discovery, normalization and selection neither start a
deployment nor obtain deployment credentials.

Select by a unique name or a typed qualified source identity. Qualified
OCI identity includes organization and full repository path. Qualified
marketplace identity includes catalog source, owning module and contribution
key. Check for ambiguity across chart metadata and marketplace offers
before requesting any activation lease. An ambiguous short name returns a
typed refusal even when one match comes from each provider. A caller must
select one exact marketplace version when multiple versions are advertised
by one provider. If a catalog snapshot is unavailable, then reject short
names and selections that depend on that source. An explicitly qualified
selection can use an available source.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-092-AC-1 | Catalog fixtures advertise multiple versions and contribution kinds. Discovery returns named server offers with unmodified version, module and source identity and cached or fetched provenance. Offline misses retain the catalog's typed errors. | Test |
| FR-092-AC-2 | A current activation fixture normalizes a server and a chart with equivalent metadata into the common model and retains the exact artifact, scope and lease on the marketplace result. Missing or stale activation and any scope or identity mismatch produce a typed refusal. | Test |
| FR-092-AC-3 | Two nested charts with one name and a marketplace server with that name produce an ambiguous unqualified selection with zero activation or dispatch calls. Each fully qualified selector returns its own origin independent of input order. An unknown selector returns a typed missing error. Unavailable catalogs block selection that depends on them. | Test |

## Dependencies

- [GHCR metadata discovery](./FR-091-ghcr-deployable-discovery.md)
- [Host integration and receipt leases](../host/FR-052-module-contribution-integration.md)
- [Catalog release metadata](../catalog/FR-084-catalog-release-metadata.md)
