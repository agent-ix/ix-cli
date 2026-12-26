---
id: FR-061
title: "Verify and admit module candidates"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: requires
---

# Verify and admit module candidates

## Description

The marketplace shall accept a candidate for installation only after verifying
its exact artifact and admitting its static declarations against host policy.
Each step produces a distinct value defined by or bound to the
[scoped receipt contract](./FR-060-scoped-module-receipts.md).

## Behavior

| From | Trigger and guard | To | Effect |
|---|---|---|---|
| Search input | Search a configured official, private, Git, local or HTTPS source, or read its validated cache. Refresh requires an explicit request and network permission. | `Discovered` | Return metadata identified by source, qualified module, version, contribution kind and provenance. Cached rows identify their origin and cache status. Discovery carries no execution or activation authority. |
| `Discovered` | Resolve a unique trusted identity with satisfiable constraints and a complete acyclic dependency closure for the target platform and scope. | `Resolved` | Return a deterministic lock of exact source, versions, digests, platform and dependency/contribution references independent of discovery order. This step starts no artifact process. |
| `Resolved` | Obtain the exact bytes. Check the current operator-controlled source and publisher binding and approved digest or trusted index evidence. Confirm the bytes match the selected digest. | `Verified` | Bind the checked bytes to their identity and evidence. Validate safely materialized content in IX-owned staging, inaccessible to registry discovery. |
| `Verified` | Read the manifest from the verified materialization using the canonical module contract. Check that its module ID and version match the resolution, and validate compatibility, artifact-relative entrypoints, contribution declarations, host reservations and registry and namespace ownership in the candidate scope. | `Admitted` | Return the `AdmittedModule` with an immutable artifact reference for the installer. Admission runs no executable and publishes no registry state. |

If an unqualified request matches more than one trusted publisher, then the
resolver shall return `module_ambiguous`. If source selections or pins
conflict, then the resolver shall return `resolution_conflict`. If the
dependency graph contains a cycle, then the resolver shall return
`dependency_cycle`. If no candidate satisfies the target platform or
version constraints, then the resolver shall return
`incompatible_candidate`. [Scoped dependency resolution](https://linear.app/agent-ix/issue/AGE-2345)
owns precedence and canonical lock selection.

If the source or publisher is untrusted, then the verifier shall return
`trust_denied`.

If bytes differ from the resolved digest, then the verifier shall return `artifact_mismatch`.

If the invocation is offline and a required exact artifact is absent, then the verifier shall return
`offline_artifact_missing` without contacting a remote source. Cache metadata can drive resolution
and still leave verification blocked.

The marketplace shall reject unsafe archive entries and symlinks before
writing their target. This includes escaping or absolute paths, paths whose
normalized forms collide on the target filesystem, link entries, special
files and any member that escapes the owned staging root. Extraction enforces
the package, entry and expanded-size limits and returns
`artifact_limit_exceeded` on overflow of any of them. The limits of one artifact
are 128 MiB for the package, 256 MiB for its expanded files and 16384 entries.
Packaging and linking apply the same limits.

If materialization fails a path or file-kind check, then the marketplace shall return `unsafe_artifact`.

If materialization cannot write its staging storage, then the marketplace shall return `storage_unavailable` and name a full disk, a used-up quota, a read-only filesystem or a denied access.

If manifest, compatibility or ownership checks fail, then the marketplace shall return
`admission_rejected` with a typed cause. The cause is the module contract's
manifest error code, `version_mismatch` when the manifest version differs from the
resolved version, `lock_mismatch` when the declarations differ from the lock, or
`invalid_deployment_definition` for an invalid
[deployment definition](./FR-180-module-deployment-definitions.md).
A route owned by another module is a
[publication conflict](./FR-062-publish-module-activations.md). These failures publish no receipt and start no process.

When the operator explicitly links a local development directory, the
marketplace shall copy its candidate content into IX-owned staging and bind
approval and verification to the fixed snapshot. Linked paths are never
executed directly. Edits in the source directory can reach an executable
binding only through another explicit link request whose new snapshot passes
the same guards.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-061-AC-1 | Reordering the same catalog results produces equal locks. Ambiguous publishers, conflicting pins, a dependency cycle and an unsupported platform each return their documented code with zero receipt writes and child starts. | Test |
| FR-061-AC-2 | Offline discovery identifies cached metadata and makes zero remote calls. Installation with one missing pinned dependency reports `offline_artifact_missing` and publishes no receipt even when catalog metadata is complete. | Test |
| FR-061-AC-3 | A fixture using a different source or publisher for valid bytes returns `trust_denied`. A trusted fixture with changed bytes returns `artifact_mismatch`. Both preserve the prior generation and record zero child starts. | Test |
| FR-061-AC-4 | Traversal, absolute, link, special-file and colliding paths fail with `unsafe_artifact`. Oversized fixtures fail with `artifact_limit_exceeded`, and a package of exactly 128 MiB installs. Each preserves sentinels outside staging and publishes no receipt. | Test |
| FR-061-AC-5 | An ID or version that differs from the resolved identity, unsupported manifest or protocol versions, unsafe entrypoints, reserved routes, duplicate contributions and namespace conflicts fail static admission with typed causes. No manifest code runs in any case. | Test |
| FR-061-AC-6 | Link an approved fixture, edit the source and select the linked contribution. The selected bytes still match the approved snapshot. A second link changes the selected bytes only after verification, approval and activation. | Test |
| FR-061-AC-7 | A member write that fails for a full disk, a used-up quota or a read-only filesystem returns `storage_unavailable` with that condition. A second member of one path returns `unsafe_artifact`. | Test |

## Dependencies

- [Manifest admission and marketplace policy](../../architecture/ADR-001-rust-ix-host.md)
- [Canonical module admission](ix://agent-ix/ix-module/FR-001)
- [Artifact installation and link implementation](https://linear.app/agent-ix/issue/AGE-2346)
- [Deterministic selection and rejection verification](https://linear.app/agent-ix/issue/AGE-2359)
