---
id: FR-085
title: "Resolve scoped marketplace dependencies"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: derives_from
---

# Resolve scoped marketplace dependencies

## Description

When the caller requests modules in one installation scope, the marketplace shall resolve a
complete acyclic set of exact artifacts for the requested platform.

## Behavior

The request names a scope, exact target platform, one or more root module
selectors with SemVer requirements and optional sources, and optional exact
artifact pins. A pin binds source, qualified identity, full version including
build metadata, platform and digest. Pins constrain matching requests in the
closure. Repeated identical pins are equivalent to one pin. Different pins for
one module, or a pin that contradicts a selected source, version requirement
or target platform, return `resolution_conflict`.

The selected marketplace instance defines the operator-provided source view.
The marketplace shall load each source snapshot under the requested catalog fetch
policy. If a snapshot is unavailable, then the marketplace shall return its
diagnostic before solving a partial view.
Root selectors may be qualified or unqualified. Root names matching more than
one publisher return `module_ambiguous` after applying any explicit source
restriction. An explicit source restriction or a matching qualified exact pin
constrains source selection. Multiple eligible sources for a qualified identity
return `resolution_conflict` before platform or version selection. Dependency
and contribution member references use qualified identities. Source restrictions
from roots, dependencies and pins must agree in a single resolution.

Select one release per qualified module. The resolver shall search module
identities with a unique source in canonical order, deferring identities
listed by multiple sources while another choice can introduce an explicit
source restriction. It tries candidate versions by descending SemVer
precedence and by ascending build metadata when precedence ties. Every chosen
release shall satisfy the target platform, all incoming version requirements,
and any pin, including its exact digest. A bundle or profile binds each named
member to a contribution on the selected artifact that owns it. Member
references to other modules add dependency edges. A member in the same module
uses the selected artifact without introducing a module dependency edge.
The resolver shall try another release after a failed choice when a satisfying
acyclic solution may exist. If no solution exists, report the first failed
choice in canonical search order. Conflicting sources, pins or jointly
unsatisfiable requirements that have individually compatible candidates
return `resolution_conflict`. A module absent from the selected view returns
`module_missing`. A missing compatible release, exact artifact or named
contribution returns `incompatible_candidate`. A cyclic chosen graph returns
`dependency_cycle`.

A request with no roots returns `resolution_request_invalid`. If an explored
closure exceeds 128 modules, or selection exceeds 4,096 candidate choices, the
resolver shall return `resolution_limit`. Resolutions read only source metadata
and may populate the existing catalog cache according to its fetch policy.
They create no install state and perform no artifact fetch, admission,
execution, deployment, project configuration change or activation.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-085-AC-1 | Permuting registered sources, entries, request roots and requirement lists yields byte-identical locks. A shared dependency constrains the search to an older compatible release when the latest release conflicts. SemVer build ties resolve deterministically. | Test |
| FR-085-AC-2 | Qualified and unqualified roots, explicit sources and exact pins select the expected identity. Ambiguous publishers, conflicting sources or pins, missing modules, and an incomplete offline source view return their respective codes. | Test |
| FR-085-AC-3 | An unsupported platform, unsatisfied version requirement, missing pin digest, conflicting dependency requirements, cyclic closure, empty request and limit exceedance return their documented codes. A lower release can avoid a cycle. | Test |
| FR-085-AC-4 | A bundle pins a named profile or service from another selected artifact. A missing member causes candidate refusal. A same-module member introduces no module dependency edge. | Test |

## Dependencies

- [Catalog release metadata](./FR-084-catalog-release-metadata.md)
- [Deterministic discovery](./FR-073-catalog-search-and-cache.md)
- [Scoped receipts](../modules/FR-060-scoped-module-receipts.md)
- [Verification and admission](../modules/FR-061-verify-and-admit-module-candidates.md)
