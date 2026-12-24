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

The public build resolves its dependency graph without private Git access. A temporary authenticated harness may link the same host against the in-development private contract. A public full build requires the approved contract handover in AD-001 and a reproducible public lockfile.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-050-AC-1 | Base and extension fixtures use the same host entrypoint. Every built-in alias resolves to the same typed operation as the canonical route given identical arguments. | bdd-spec-by-example |
| FR-050-AC-2 | Help and completion for admitted routes require no executable spawn or remote refresh. A reserved route without an active provider returns Refused with its activation instructions. | bdd-spec-by-example |
| FR-050-AC-3 | A clean public checkout resolves and builds the standard target with no private credentials. Its resolved dependency graph and lockfile contain zero private sources. | e2e-testing |
| FR-050-AC-4 | The authenticated conformance target invokes the same dispatcher. Its manifest and protocol conformance cases use the canonical contract types and fixtures for the tested revision. | bdd-spec-by-example |
| FR-050-AC-5 | A post-handover source inspection finds one owner for the v1 manifest, wire types and generated schema. The public host and private SDK consume that owner without a reverse dependency. | inspection |

## Dependencies

- [Rust host contract](./FR-047-rust-host-contract.md)
- [Compatibility baseline](../../../docs/compatibility.md)
- [System architecture](../../assurance/AD-001-ix-application.md)
