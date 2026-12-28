---
id: FR-186
title: "Supply the official catalog and generate it from one source list"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-072"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-074"
    type: requires
---

# Supply the official catalog and generate it from one source list

## Description

The `ix` distribution shall register the official catalog and generate its index
from the source list that also produces the agent plugin catalogs.

## Behavior

The distribution supplies one `official` source: publisher `agent-ix`, index
`https://raw.githubusercontent.com/agent-ix/agent-plugins/HEAD/ix-index.json`.
Search, element discovery and install read it ahead of operator registrations.
It is never persisted, and an operator cannot register or remove the `official`
ID. The top-level publisher of the index must be `agent-ix`. It names who
operates the catalog. A module of another publisher carries its own publisher,
as [FR-072](./FR-072-catalog-sources.md) defines.

The index is published later than this host. If the source answers that the
index does not exist (HTTP 404) and no snapshot of it is cached, then the host
shall skip the source with one note. While the host is offline without a cached
snapshot, the host shall skip the source in the same way. A skipped source is
not a failure: search, listing and install continue with the other sources, and
the exit code stays that of a complete result. If the operator names `official`
as the source, then the host shall report the same answer as a failure. Every
other fetch, validation or cache failure is reported as
[FR-073](./FR-073-catalog-search-and-cache.md) requires.

A distribution can carry a bundled catalog: the directory `ix-catalog` beside the
`ix` executable, with an `ix-index.json` of the publisher `agent-ix` and the
packages at the locations that the index names. It is a copy of a part of the
official catalog. It can also hold the
[specification modules](./FR-187-starter-bundle.md#specification-modules) of the
starter set, which are no part of the catalog. No setting names another directory. The host shall use it for
the `official` source only when no snapshot is cached and the host is offline,
the index is not published, or the fetch fails or times out. Search rows then
have the origin `bundled`. A module that is installed from it has the source
`official`. The host shall never copy a bundled index to the snapshot cache, so
the next successful fetch replaces it. If the bundled index is present and
invalid, then the host shall report `catalog_index_invalid`. A distribution
without this directory has no bundled catalog, and the rules above apply
unchanged.

`IX_OFFICIAL_CATALOG=off` removes the source from the host for one environment,
such as a site without network access. `on` and an unset value keep it. If the
setting has another value, then the host shall refuse it.

`ix marketplace index <source-list> --output-dir <directory> --from-source-list`
reads `agent-plugins` `catalog.json`. An entry is listed only when its `ix`
object carries a `published` release; name and digests come from that object,
group and description from the entry itself, and contribution kinds from the
release. `plugins` entries and `modules` entries (modules that are not agent
plugins) are read alike. Other keys belong to the agent catalog generator and
are ignored. No digest is ever supplied by the generator. The `publisher` of the
`ix` object, the `review` of its `published` release and the top-level
`publishers` and `withdrawals` of the list go into the index unchanged.

The generator adds the [`packages`](./FR-084-catalog-release-metadata.md) of each
published release, because the catalog repository holds no packages:

| Entry | Repository | Tag |
|---|---|---|
| `packages` of the entry is present | Its `repository` | Its `tag` |
| Another entry of `agent-ix` | `repo` of the entry | `v<version>` |
| Entry of another publisher | `repository` of that publisher in `publishers` | `v<version>` |

A repository of an `agent-ix` entry belongs to the GitHub account `agent-ix`. If an
`agent-ix` entry has neither `packages` nor `repo`, or if an entry of another
publisher has `packages`, then the generator shall refuse the list. It shall also
refuse `packages` inside `release`, because the list has one place for it.

The generator refuses `assignments`, because the official index cannot carry them.

A change that adds or changes a published entry runs `ix module validate` and
`ix module test` on the exact artifact it names before merge.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-186-AC-1 | A fresh root searches and installs from the `official` source bound to `agent-ix` with no registration; registering the `official` ID is refused for every kind of location. | Test |
| FR-186-AC-2 | A source list yields an index with each published entry's module name, version, group, description and release, and omits entries without a release. A malformed list is refused and preserves the previous index. | Test |
| FR-186-AC-3 | With no published index and no snapshot, online and offline, a search over all sources returns the rows of the other sources, one note and exit 0. A search that names `official` fails. A 404 with a cached snapshot, a timeout and an invalid index are reported as failures. | Test |
| FR-186-AC-4 | With `IX_OFFICIAL_CATALOG=off` the source list has only operator registrations and no request reaches the official host. An unknown value is refused. | Test |
| FR-186-AC-5 | A source list with a second publisher, a review and a withdrawal yields an index that carries them. A list with `assignments` is refused. | Test |
| FR-186-AC-6 | With a bundled catalog and no snapshot, an offline search and a search with an unpublished or unreachable index return the bundled rows with the origin `bundled`, no note and exit 0, and write no snapshot. With a cached snapshot the bundled index is not used. An invalid bundled index is reported. | Test |
| FR-186-AC-7 | The index names `packages` for each row of the table above. A list is refused for a repository of another account in an `agent-ix` entry, for an `agent-ix` entry without a repository, for `packages` in an entry of another publisher and for `packages` inside `release`. | Test |

## Dependencies

- [Catalog sources](./FR-072-catalog-sources.md)
- [Index generation](./FR-074-generate-ix-index.md)
- [Release metadata](./FR-084-catalog-release-metadata.md)
