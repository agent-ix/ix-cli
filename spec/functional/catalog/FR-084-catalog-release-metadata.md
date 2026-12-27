---
id: FR-084
title: "Read catalog release metadata"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-072"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: derives_from
---

# Read catalog release metadata

## Description

When a V1 catalog entry includes release metadata, the marketplace shall
validate the metadata before using that entry as a resolution candidate.

## Behavior

A V1 entry can include a `release` object with the following fields.

| Field | Value |
|---|---|
| `artifacts` | A nonempty list of `{ platform, digest }` records, with one record per exact `os/arch` pair. Platform components use lowercase Rust-style OS and architecture names, with lowercase ASCII letters, digits and underscores. A digest uses `sha256:` followed by 64 lowercase hexadecimal digits. |
| `dependencies` | A list of `{ module, version, source? }` requirements. The module is a qualified `publisher/name` string. Version uses SemVer requirement syntax. Source, when present, constrains the source ID. A release declares at most one requirement per qualified module. |
| `host` | Optional SemVer requirement on the version of `ix`, equal to `compatibility.host` of the module manifest. It informs an operator before a download. The manifest alone decides admission. |
| `packages` | Optional `{ repository, tag }` of the public GitHub release that holds the packages, as [FR-116](./FR-116-locate-locked-artifacts.md) reads it. `repository` is a GitHub `owner/name`. The owner has at most 39 letters, digits and hyphens, and the name at most 100 letters, digits, dots, underscores and hyphens. `tag` has at most 128 letters, digits, dots, underscores, plus signs and hyphens. The name and the tag are not a dot or dot-dot. |
| `contributions` | A nonempty list of `{ key, members }` records, with a distinct `{ kind, name }` key per contribution. Names use the same path-safe grammar as module names. A member is the module contract's `{ module, kind, name }` contribution reference. A profile can reference commands, servers or elements. A bundle can also reference profiles. An external member requires its owning module in the same resolution. |

If a release has `packages`, then each of its artifacts shall have a `location` that is
one file name, the name of the release asset. If the entry belongs to a listed
publisher, then the repository shall be the one that `publishers` records for that
publisher on `https://github.com/`, compared without case. If a rule for `packages` is
broken, then the marketplace shall refuse the index with `catalog_index_invalid`.

The named contribution kinds shall equal the advertised contribution kinds.
Member references shall be distinct within each declaration. Entries without
the optional release object remain discoverable and have no resolvable artifact.
The qualified release identity and each dependency or member identity shall
fit the 64-byte storage namespace specified by
[ADR-001](../../architecture/ADR-001-rust-ix-host.md#module-storage-identity).
Catalog, lock, receipt and manifest records use the module contract's qualified
module ID and contribution reference types, which enforce that limit.
The existing strict index decoder, source/publisher check and size limit apply
to extended entries. The index writer shall sort artifacts, requirements,
contributions and member references by their typed identities.
Candidate data describes artifact intent. The verification authority remains
the operator-controlled trust policy in
[artifact verification and admission](../modules/FR-061-verify-and-admit-module-candidates.md).

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-084-AC-1 | A V1 index combines a discovery-only entry with a release entry. Both appear in search, and reordered release fields produce identical encoded indexes. A release with a `host` requirement keeps it, and a release without one encodes no `host` member. | Test |
| FR-084-AC-2 | Unknown fields, repeated identification keys, unsupported member kinds, inconsistent advertised kinds, invalid digests or platforms, malformed requirements, empty artifact lists and qualified release or reference identities exceeding the storage namespace limit return `catalog_index_invalid`. Discovery-only entries retain their existing identifier grammar. | Test |
| FR-084-AC-3 | A release with `packages` encodes again to the same members. A malformed repository or tag, an unknown or explicit null member, an artifact without a location or with a directory in it, and a repository that differs from the listed one of another publisher return `catalog_index_invalid`. | Test |

## Dependencies

- [Configured marketplace sources](./FR-072-catalog-sources.md)
- [Module verification and admission](../modules/FR-061-verify-and-admit-module-candidates.md)
