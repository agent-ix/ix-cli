---
id: FR-050
title: "IX composition and build topology"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: requires
---

## Description

The Rust product shall assemble one command registry through one workspace entrypoint. [AD-001](../../assurance/AD-001-ix-application.md) defines the crate graph and source-availability decision for the module contract.

## Behavior

Native routes, aliases, first-party reservations and admitted contributions enter the same registry snapshot. Parsing a route produces a typed operation. Execute a built-in handler through narrow provider ports or launch an admitted executable through the host. Treat help, version and static completion as inspection of that registry. Optional absence, incompatibility, trust refusal and runtime failure are distinct dispositions. Human and machine modes reuse kit output, provenance and outcome types. Preserve legacy exceptions classified in the compatibility baseline.

When an approved contract revision is publicly available, the public workspace shall lock the Rust module contract to that revision of `agent-ix/ix-module`. The standard host and its conformance target use that same revision and entrypoint. Both targets resolve and build without private source or SDK access.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-050-AC-1 | Base and extension fixtures use the same host entrypoint. Every built-in alias resolves to the same typed operation as the canonical route given identical arguments. | bdd-spec-by-example |
| FR-050-AC-2 | Help and completion for admitted routes require no executable spawn or remote refresh. A reserved route without an active provider returns Refused with its activation instructions. | bdd-spec-by-example |
| FR-050-AC-3 | A clean public checkout without private credentials resolves the locked `ix-module` revision and builds the standard and conformance targets. The workspace dependency declarations, resolved graph and lockfile contain zero private sources. | e2e-testing |
| FR-050-AC-4 | The credential-free conformance target exercises the standard dispatcher with the canonical manifest and protocol types and fixtures from the locked `ix-module` revision. The valid executable fixture works through manifest admission and structured dispatch. Invalid manifests are rejected before spawn and invalid protocol frames yield a protocol error without a final payload. | bdd-spec-by-example |
| FR-050-AC-5 | Source inspection identifies `agent-ix/ix-module` as the sole owner of the v1 manifest, wire types, generated schema and canonical conformance fixtures. The public host imports that contract. The contract has zero dependencies on the host or SDK-only packages. | inspection |

## Dependencies

- [Rust host contract](./FR-047-rust-host-contract.md)
- [Compatibility baseline](../../../docs/compatibility.md)
- [System architecture](../../assurance/AD-001-ix-application.md)
