---
id: FR-116
title: "Locate exact locked artifacts"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-086"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: derives_from
---

# Locate exact locked artifacts

## Description

When an install needs a locked artifact, the marketplace shall obtain bytes
for the exact source and artifact identity from an eligible local copy or
from a locator bound to that configured source.

## Behavior

The optional `location` in a V1 release artifact record is a source-relative
package path. It consists of slash-separated nonempty ASCII components
containing letters, digits, dots, underscores or hyphens. The path excludes
dot and dot-dot components and is at most 1,024 bytes. A present field must be
a valid string. Entries with no locator remain valid discovery and resolution
inputs. A locator never enters the resolution lock or supplies approval or
trust evidence.

For a local source, resolve the locator from the configured index directory
with contained, symlink-free lookup to a regular file. That directory is the
parent of the configured index path. The operator may configure a path whose
directory or index file is a symlink, with the same meaning as in a catalog
search. Containment applies to the locator below the directory. For an HTTPS,
official or private source, resolve it from the configured index directory
at the same HTTPS origin, with redirects refused. Private transport
authorization remains bound to the configured source. For a Git source,
read the regular blob from the configured index directory at its pinned
commit. The source adapter shall apply its existing transport policy.
Local and offline artifact reads shall perform zero
remote fetches. Catalog searches never retrieve artifact packages.
Explicit offline installation may use a local source,
an exact retained artifact or a package of the
[bundled catalog](./FR-186-official-catalog.md). For the official source the
reader first looks in the bundled catalog for a package with the locked digest,
online and offline, and fetches only what it lacks. A remote read uses the package limit of
[verification](../modules/FR-061-verify-and-admit-module-candidates.md) and
stops at the first byte over it.

The artifact reader shall select metadata only for the complete locked
identity. If the trusted source lacks exact release metadata for a supplied
lock, then the marketplace shall return `release_metadata_unavailable`
before attempting to obtain package bytes. A current source and publisher binding
is required before retrieval. Exactly matching metadata and available bytes
remain subject to [verification](../modules/FR-061-verify-and-admit-module-candidates.md)
even on a cache hit. If an offline request lacks eligible bytes, then the
reader shall return `offline_artifact_missing`. If an online request cannot
locate or obtain the exact bytes, then the reader shall return
`artifact_unavailable`. Neither condition authorizes a fallback to another
source or release.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-116-AC-1 | An index containing records with missing and valid locators round-trips with unchanged lock bytes. Absolute, escaping, encoded, empty, oversized and explicit null locators return `catalog_index_invalid`. | Test |
| FR-116-AC-2 | Install a trusted package from a configured local index while offline with zero network and credential calls. An index path through a symlinked directory or a symlinked index file installs the same package. A locator escaping through a symlink yields no package. A missing pinned dependency returns `offline_artifact_missing` with no publication. | Test |
| FR-116-AC-3 | An online lookup requests only the locked identity at the bound source. A supplied lock whose exact release is absent returns `release_metadata_unavailable`, including when another source has a matching release for the same module, version, platform and digest. After exact metadata validation, a redirect, absent locator with no cache hit, or missing pinned Git blob yields `artifact_unavailable`. Located bytes with a wrong digest yield `artifact_mismatch`. | Test |
| FR-116-AC-4 | Install from the official source online with a bundled catalog. With an unpublished index, a bundled package installs with no package request. With a published index that also lists a package that the bundle lacks, only that package is requested, once. | Test |

## Dependencies

- [Configured marketplace sources](./FR-072-catalog-sources.md)
- [Catalog release metadata](./FR-084-catalog-release-metadata.md)
- [Artifact verification](../modules/FR-061-verify-and-admit-module-candidates.md)
