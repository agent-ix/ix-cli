---
id: FR-086
title: "Encode and validate scoped resolution lockfiles"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-085"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: derives_from
---

# Encode and validate scoped resolution lockfiles

## Description

When the caller records a resolution, the marketplace shall produce a lockfile
that binds its exact artifact and contribution closure to one installation scope.

## Behavior

A user scope binds a canonical IX state root. A project scope also binds a
canonical project directory selected by the host. Scope construction resolves
existing directory aliases and refuses unavailable directories or paths that
cannot be represented in the UTF-8 JSON lock format. The same state root may
contain independent user and project scopes, and different project directories
have separate scope identities.

The lockfile is a V1 UTF-8 JSON document with `schema_version`, `scope`,
`platform`, `roots` and `artifacts`. Each artifact contains its exact source,
qualified module, version, target platform and digest, its direct selected
dependency module IDs, and its named contribution declarations and member
references. Dependency and member references name the corresponding exact
artifact by its unique module ID in this lock. A lock represents intended
content. Install approval and current verification remain separate authority.
The V1 format admits at most 128 artifacts.

The encoder shall emit the canonical order for roots, modules, dependency IDs,
contributions and members. The decoder shall validate the supported schema,
closed field sets, identity grammar and the qualified storage namespace in
[ADR-001](../../architecture/ADR-001-rust-ix-host.md#module-storage-identity),
expected scope, unique module selection,
target platform, reachability from roots, complete dependency and contribution
references, and an acyclic dependency graph. It shall normalize order on read.
Documents larger than 1 MiB return `resolution_lock_too_large`. Other malformed
or mismatched documents return `resolution_lock_invalid`. A valid decode
returns only a lock, including when the caller reads it from an untrusted
project. Resolution, encoding and decoding shall leave install and activation
state unchanged. Publishing a receipt or activating requires the independent
checks under [module activation](../modules/FR-062-publish-module-activations.md).

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-086-AC-1 | Round-trip user scope and distinct project scope locks. A directory alias selects the same scope. Cross-root, cross-project and user-versus-project reads refuse. Reading a valid project lock changes neither project nor marketplace install state. | Test |
| FR-086-AC-2 | A reordered lock reencodes identically. Unknown fields, unsupported schema, malformed or oversized qualified identities, platform mismatch, duplicates, cycles, missing or unreachable nodes, invalid member references and oversized input refuse with their documented code. A lock with 128 artifacts decodes. The same graph extended to 129 otherwise valid artifacts returns `resolution_lock_invalid`. | Test |

## Dependencies

- [Module dependency resolution](./FR-085-resolve-marketplace-dependencies.md)
- [Scoped receipts and approval](../modules/FR-060-scoped-module-receipts.md)
- [Module activation](../modules/FR-062-publish-module-activations.md)
