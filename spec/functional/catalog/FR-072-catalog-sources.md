---
id: FR-072
title: "Read configured marketplace catalog sources"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: references
---

# Read configured marketplace catalog sources

## Description

When a catalog is requested, the marketplace shall validate its metadata against
an operator-selected source registration before exposing any entries.

## Behavior

Each source has its own path-safe ID, permitted publisher and locator. Official
and private registrations use HTTPS. Only the IX distribution can supply an
official registration to discovery. The operator registry refuses official
registrations, including records read from its persisted file. Operator additions can name a custom
HTTPS endpoint, a Git repository over HTTPS at a full commit ID, or an absolute
local JSON file. A Git registration reads the root `ix-index.json` from that
commit. Source IDs are unique within a request. An input URL must have a host
and must exclude credentials, query parameters and fragments. Locator text
uses at most 4096 bytes. A network read has a
deadline of 30 seconds for an index and 20 minutes for a package. Network reads
authenticate TLS peer identity and refuse redirects. The only exception is a package in a GitHub release, under
[FR-116](./FR-116-locate-locked-artifacts.md). The
HTTPS transport uses only explicit source-bound authorization supplied by its
caller. It ignores ambient authentication and proxy settings. A Git read uses
an isolated temporary repository and prohibits ambient credentials, repository
checkout and execution of publisher content. The Git adapter stops acquisition
if the staging pack grows past 576 MiB: the 512 MiB of the largest package and
64 MiB for the other files of the commit. The limit is the same for a read of
the index, because each read acquires the whole commit, with the packages in it. The index
deadline covers that whole acquisition, so a Git source should keep large packages
in a GitHub release, under [FR-116](./FR-116-locate-locked-artifacts.md).
Git acquisition requires Git 2.38 or newer with HTTPS and the selected object
format available. A missing or unrecognized executable, older version, or
unsupported repository object format returns `catalog_git_unavailable`. A
failed acquisition with supported Git returns its transport diagnostic.

A private HTTPS registration can carry a qualified `namespace/key` reference
supplied with `--credential-ref`. The marketplace resolves the reference only
when fetching that exact private source. If the credential lookup is unavailable,
then transport fails with `catalog_credential_unavailable` before a network
request. Registry and cache records store the reference alone. The real secret
backend and its resolution policy are owned by AGE-2340.

A V1 catalog is UTF-8 JSON with `schema_version: 1`, `publisher` and `entries`.
Each entry has `name`, a SemVer `version`, and a nonempty distinct list of
`contributions` chosen from `command`, `server`, `element`, `profile` and
`bundle`. An entry can also carry a `group` and a `description`. Source IDs, publishers and module names use lowercase ASCII identifiers
beginning with a letter and followed by letters, digits or hyphens, up to 64
bytes each. Catalog decoding rejects unknown fields or values, unsupported
versions and duplicate `(name, version)` pairs. The catalog encoded size limit is
1 MiB.

The format also has members for publishers, reviews, withdrawals and root
assignments. A released host refuses an unknown member, so the format holds
them before the host acts on them. Each one is optional.

| Member | Value |
|---|---|
| `publishers` | A list of `name` and `repository` (an HTTPS URL): the other publishers whose modules the index lists |
| `publisher` in an entry | One of the listed publishers. An entry without it belongs to the publisher of the catalog. |
| `review` in an entry | `reviewer` and `date` (`YYYY-MM-DD`) of the accepted change |
| `withdrawals` | A list of `module`, `version`, `digests`, `status` (`advisory`, `blocked` or `lifted`), `reason`, `revision` (a positive integer) and an optional `replacement` version |
| `assignments` | A list of `root`, `module` and `environment`: a command root for a listed `agent-ix` module, with the names of additional variables. A name can be a prefix that ends in `_*`. |

Names in `publishers`, pairs of module and version in `withdrawals` and roots in
`assignments` are distinct. The list of publishers does not contain the
publisher of the catalog. A withdrawal names a module of a publisher that the
index can list and at least one digest. Only the official index can carry
`publishers`. Only the index of a private registration can carry `assignments`.
If an index breaks one of these rules, then the marketplace shall refuse it with
`catalog_index_invalid`.

Search and resolution use the publisher of each entry under
[FR-202](./FR-202-listing-provenance.md). The host applies withdrawals under
[FR-203](./FR-203-withdrawn-releases.md) and reads root assignments under FR-200.

The declared publisher must equal the operator's registered publisher
for that source, including when a cache entry is reopened. Discovery metadata
carries no authority for installation, activation or execution. The installer
owns artifact trust and verification under the module lifecycle contract.

`ix marketplace add owner/repo` registers the root index from the default branch
via `https://raw.githubusercontent.com/owner/repo/HEAD/ix-index.json`. The
lowercase owner supplies the publisher and the lowercase owner and repository
derive the source ID, with dots and underscores in the repository mapped to
hyphens. Operators can also use `ix marketplace add <source>` with explicit
`--publisher`, `--kind`, `--location` and a `--revision` for Git. A duplicate
source ID requires a different explicit ID or removal of its prior registration.
`ix marketplace list` enumerates the current registrations in source-ID order.
`ix marketplace remove <source>` unregisters one registration by ID. These
routes work without any provider call. The selected user config root owns the
versioned `marketplace/sources.json` registry. A writer serializes updates under
that root and atomically publishes the complete registry. When a marketplace
route creates the selected user config root, the registry directory or the cache
directory, it shall create each missing directory with owner-only access under
any umask. It shall leave the mode of an existing directory unchanged. Project configuration
has no authority to add a registration. Removing a source makes its snapshots
ineligible for search under the remaining configuration.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-072-AC-1 | Official, private, Git, local and HTTPS fixture registrations yield distinct source identities and the matching registered publisher. Duplicate source IDs, malformed locators and a mismatched catalog publisher return typed failures. | Test |
| FR-072-AC-2 | Unknown fields or contribution kinds, unsupported versions, malformed identities or SemVer, duplicate entries or contribution kinds, empty contribution lists and oversized inputs are refused before they produce discovery records. | Test |
| FR-072-AC-3 | Transport follows the registered locator, refuses redirects, and uses neither ambient credentials nor a checkout. A local file and a pinned Git object can return an index using the same strict decoder. Transport failure and an unavailable Git prerequisite supply distinct typed errors. A pack over the staging limit is refused, and an index is read from a commit that also holds a package of the largest size. | Test |
| FR-072-AC-4 | The native add, list and remove routes persist the expected source ID, publisher and locator across invocations. Repository shorthand and explicit local registration are accepted. Duplicate, malformed, and operator-supplied official inputs preserve the registry and a separate selected user root sees none of the registrations. | Test |
| FR-072-AC-5 | A private registration persists its credential reference. Lookup receives the exact private source binding, and a missing lookup refuses before sending a request. Listing, cached offline search and non-private sources make no credential lookup. | Test |
| FR-072-AC-6 | Under umask `0002`, `ix marketplace add` on an absent root creates the root and registry directory with mode `0700`, and an age credential operation then succeeds in that root. The same command on an existing `0775` root succeeds and leaves its mode unchanged. | Test |
| FR-072-AC-7 | An index with every optional member decodes, and encodes again to the same members. Each broken rule for these members is refused with `catalog_index_invalid`. `publishers` outside the official source and `assignments` outside a private source are refused. Search and resolution distinguish the same name and version from different publishers. | Test |

## Dependencies

- [Marketplace and activation boundaries](../../architecture/ADR-001-rust-ix-host.md)
- [Marketplace and host ownership](../../assurance/AD-001-ix-application.md)
- [Host discovery and contributions](../host/FR-052-module-contribution-integration.md)
- [Artifact verification and admission](../modules/FR-061-verify-and-admit-module-candidates.md)
- [Git 2.38 acquisition options](https://git-scm.com/docs/git-fetch/2.38.0)
