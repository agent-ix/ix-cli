---
type: master-requirements
name: ix-cli
org: agent-ix
component_type: cli
tags:
  - rust
  - modules
  - command-line
implementation_language: rust
depends_on: []
relationships:
  - target: "ix://agent-ix/ix-ui"
    type: "consumes"
    cardinality: "1:1"
  - target: "ix://agent-ix/auth-service"
    type: "calls"
    cardinality: "1:1"

standards_alignment:
  - iso-iec-ieee-29148
  - ieee-828
title: "Master Requirements Specification"
---

# Master Requirements Specification

## 1. Purpose

Define the command host, its providers and its distribution as one product.
The detailed requirements retain criterion IDs across delivery changes.

## 2. Scope

This workspace owns local orchestration, credentials, module admission and
native installation. It consumes service and cluster protocols defined by
their owners. A module keeps its own application behavior and release policy.

## 3. System Overview

The Cargo workspace builds a single `ix` command host. Operators choose a
configuration root, a cluster and the installed modules they trust. Each
provider contributes a declarative command or a supervised process. One
registry resolves all command paths. [ADR-001](./architecture/ADR-001-rust-ix-host.md) records
the host boundary and [AD-001](./assurance/AD-001-ix-application.md) assigns ownership.

## 4. Requirements Architecture

| Surface | Owning criteria |
|---|---|
| Host, rendering, lifecycle and composition | FR-047 through FR-052 in the [host contracts](./functional/host/index.md) |
| Configuration and credential storage | FR-075 through FR-077 and [secret storage](./functional/secrets/index.md) |
| Deployment, identity, cluster lifecycle and tunnels | [Local operations](./functional/local/index.md) |
| Repository sources, discovery and scaffolding | FR-144 through FR-148 under [elements](./functional/elements/index.md) |
| Service login, flow and tool routes | [Optional providers](./functional/optional/index.md) |
| Admission, installation and dispatch | [Module lifecycle](./functional/modules/index.md) and [catalogs](./functional/catalog/index.md) |
| Distribution and rollback | FR-057, FR-204, FR-205 and FR-214 in the [host contracts](./functional/host/index.md) |

The host owns parsing, diagnostics, stream separation and typed outcomes.
Installed providers contribute through the admitted module contract.
A provider handles its domain rules. A missing provider cannot prevent help,
version or independent local commands. A reserved command keeps its provider
identity when the provider is unavailable.

The [earlier master](https://github.com/agent-ix/ix-cli/blob/9edc644218a684a24a03a5d7ae74c5608bb56847/spec/spec.md) records the old command tree, configuration layout and framework contracts.

## 5. References

[FR-206](./functional/host/FR-206-retire-typescript-packages.md) governs retirement.
Read npm source paths, component names, test snapshots and command spellings
against the [pinned baseline](../docs/compatibility.md). The native contracts
above govern intentional differences. Users keep the rollback path to the
last published TypeScript version. The
[retirement record](../plan/age-2382-retire-typescript.md) lists moved and
withdrawn criteria and the evidence required before removal.

## 6. Verification

Acceptance criterion IDs bind Rust tests through the workspace trace
attributes. Use `quire matrix --scope . --format json` for current bindings.
The [historical test matrix](./tests.md) describes the comparison host.
The replay stays outside the Cargo workspace. A normal host build reads the
Rust source tree. A full parity run uses the separately supplied reference.
