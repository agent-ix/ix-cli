---
id: FR-073
title: "Search validated marketplace catalog metadata"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-072"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
---

# Search validated marketplace catalog metadata

## Description

When an operator searches marketplace catalogs, the marketplace shall return
deterministically ordered metadata and identify the provenance of each record.

## Behavior

Default search reads the last validated snapshot for each requested source.
Online search fetches an absent snapshot. Offline search uses only the cache,
including for a local source, and rejects explicit refresh before fetching.
Each result carries source ID, publisher, name, version, contribution kinds,
origin (`fetched` or `cached`), and the age in seconds since the snapshot was
fetched. Age is informational and a future timestamp reports age zero.
Search matches a case-insensitive substring of the name or qualified
`publisher/name`. Rows sort by name, publisher, source ID and descending SemVer,
including a stable tie break between distinct build metadata strings. Results
identify each selected source that has no usable snapshot, even when other
sources return results. A source can be selected by exact source ID.

Explicit refresh reads a source again, validates the complete candidate and
atomically replaces that source's last snapshot. Validation or fetching failure
preserves the previous snapshot. Snapshot reuse requires the same source ID,
registered publisher and locator. Invalid persisted data returns `cache_invalid`,
including when the nested V1 index exceeds its 1 MiB byte limit. A binding change
makes the old snapshot a cache miss. Refresh
remains available to recover from invalid persisted data. A per-source
snapshot uses one strict versioned reader and writer under the host-selected
cache directory.

`ix search [query]` and `ix marketplace search [query]` run the same discovery
operation. `--source` restricts the view, `--offline` selects cache-only search,
and `--refresh` or `ix marketplace refresh` explicitly refreshes. Combining
offline and refresh returns `offline_catalog_refresh` before performing I/O.
The host uses `marketplace` below the selected cache root for snapshots.
The CLI reports source failures on diagnostics and returns discovery rows on
the result stream. Search and refresh offer JSON rows with the same metadata.

An exact selection accepts `name` or `publisher/name` and may be restricted by
source ID. If an unqualified exact selection matches multiple publishers, then
the marketplace shall return `module_ambiguous` even if one publisher also has
matches in multiple source IDs. If matches for the single remaining publisher
and name come from multiple source IDs, then the marketplace shall return
`resolution_conflict`. Candidates are confined to one publisher and source
before the separate version and platform resolver runs. A missing name has a
typed outcome. If a requested source has no usable snapshot, then exact
selection returns the source's failure before taking a partial view as unique.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-073-AC-1 | A seeded offline search returns source, publisher, version, contribution kind and cache age with zero fetches. A missing cache and an explicit offline refresh produce their typed diagnostics with zero fetches. | Test |
| FR-073-AC-2 | A cache miss fetches online. A failed refresh preserves the prior snapshot. A successful refresh survives reopening, and a publisher or locator change cannot replay the old cache entry. | Test |
| FR-073-AC-3 | Reordered inputs return equal ordered results. An unqualified name across publishers reports `module_ambiguous`, the same qualified name across sources reports `resolution_conflict`, and an explicit selection returns only the chosen publisher and source. Selection refuses an incomplete source view. | Test |
| FR-073-AC-4 | Malformed persisted data returns `cache_invalid`. An explicit valid refresh recovers that source without replacing other source snapshots. | Test |
| FR-073-AC-5 | The two native search routes return equivalent fixture rows. After refresh, offline search reads a cached row even when the source is unavailable. Offline refresh refuses with its typed code and a removed source no longer appears. | Test |

## Dependencies

- [Source registration and index validation](./FR-072-catalog-sources.md)
- [Host discovery and contributions](../host/FR-052-module-contribution-integration.md)
- [Module lifecycle and contribution integration](../../integration/IT-002-module-lifecycle-and-contributions.md)
