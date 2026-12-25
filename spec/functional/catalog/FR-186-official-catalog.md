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
ID. The index must assert publisher `agent-ix`. Until the index has been
fetched, discovery reports the source failure and, offline, reads the cached
snapshot and labels its rows as cached.

`ix marketplace index <source-list> --output-dir <directory> --from-source-list`
reads `agent-plugins` `catalog.json`. An entry is listed only when its `ix`
object carries a `published` release; name and digests come from that object,
group and description from the entry itself, and contribution kinds from the
release. `plugins` entries and `modules` entries (modules that are not agent
plugins) are read alike. Other keys belong to the agent catalog generator and
are ignored. No digest is ever supplied by the generator.

A change that adds or changes a published entry runs `ix module validate` and
`ix module test` on the exact artifact it names before merge.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-186-AC-1 | A fresh root searches and installs from the `official` source bound to `agent-ix` with no registration; registering the `official` ID is refused. | Test |
| FR-186-AC-2 | A source list yields an index with each published entry's module name, version, group, description and release, and omits entries without a release. A malformed list is refused and preserves the previous index. | Test |

## Dependencies

- [Catalog sources](./FR-072-catalog-sources.md)
- [Index generation](./FR-074-generate-ix-index.md)
- [Release metadata](./FR-084-catalog-release-metadata.md)
