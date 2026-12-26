---
id: FR-138
title: "Package a module for a marketplace"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/authoring/FR-136"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-074"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-116"
    type: requires
---

# Package a module for a marketplace

## Description

When an author packages a module, IX shall write one reproducible
package and record it in the marketplace index of an existing output
directory.

## Behavior

`ix module package <path> --output-dir <directory> [--platform <os/arch>] [--json]`
validates a module directory or package for the selected platform under the
[candidate rules](./FR-136-validate-module-candidate.md) before it writes
output. An output directory inside the module directory returns
`output_inside_module`.

The package is an uncompressed USTAR archive of the captured copy. It contains
every directory and regular file in path order. The only metadata it keeps is
the executable flag. Equal paths, bytes and executable flags give equal package
bytes. IX shall reopen the package with the installer's reader and compare the
extracted tree with the captured copy before publication. A path that USTAR
cannot represent returns `unsafe_artifact`.

The package file is `<name>-<version>-<os>-<arch>.tar`, with `_` in place of
`+` in the version. IX publishes it by atomic replacement and then updates
[`ix-index.json`](../catalog/FR-074-generate-ix-index.md) in the same
directory with the module's contributions, its `compatibility.host` requirement
and the package's platform, digest
and [location](../catalog/FR-116-locate-locked-artifacts.md). A failure before
the index update leaves the index unchanged. Concurrent runs for one output
directory are serialized.

| Existing index state | Result |
|---|---|
| No index | Create one for the module's publisher. |
| Another publisher | Return `catalog_publisher_mismatch`. |
| No release of this version | Add the release without dependency requirements. |
| The version without this platform | Add the platform to the release and keep its dependency requirements. |
| The version, platform and digest | Keep the index. |
| The version and platform with another digest | Return `release_conflict`. |
| The version with other contributions or another host requirement | Return `release_conflict`. |
| An index that the new entry would extend past 1 MiB | Return `catalog_index_too_large`. |

A refusal changes neither the index nor any package file. Every other entry
stays as it is. The manifest carries no version requirement on
other modules. Members owned by another module bind at resolution. An author
who needs a version requirement adds it to the
[index input](../catalog/FR-074-generate-ix-index.md).

The report names the module, version, platform, package digest, package path
and index path. Packaging contacts no source, starts no process and changes no
installation.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-138-AC-1 | Copies of a module with other timestamps and creation order give byte-identical packages. Changing one byte or one executable flag changes the digest. | Test |
| FR-138-AC-2 | A structured and passthrough executable module and a declarative module with a server, an element and a profile are packaged into one output directory. The directory is registered as a local marketplace. Both modules are found by search, resolved, installed and activated offline from the packaged bytes. The installed executable completes its structured exchange. The server start target never runs. | Test |
| FR-138-AC-3 | A second package of the same content keeps the output bytes. Another platform joins the same release. Other bytes, contributions or another host requirement for a published version return `release_conflict`, and another publisher returns `catalog_publisher_mismatch`. An entry that fills the index to 1 MiB is published, and one more byte returns `catalog_index_too_large`. Each refusal keeps every output byte. | Test |
| FR-138-AC-4 | Every directory that fails validation leaves the output directory empty. An output directory inside the module returns `output_inside_module`. A path beyond the USTAR limit returns `unsafe_artifact`. | Test |
| FR-138-AC-5 | A package whose bytes change after publication returns `artifact_mismatch` at installation, and an index that names other contributions returns `admission_rejected`. Neither publishes a receipt. | Test |
| FR-138-AC-6 | While another process holds the output directory, a run publishes nothing. Concurrent runs for different platforms then all succeed, and the index lists every package. | Test |

## Dependencies

- [Catalog release metadata](../catalog/FR-084-catalog-release-metadata.md)
- [Installation of exact locked artifacts](../catalog/FR-116-locate-locked-artifacts.md)
- [Contribution comparison at installation](../modules/FR-117-admit-locked-contributions.md)
