---
id: FR-145
title: "List elements from taps, catalogs and IX"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-144"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-010"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-083"
    type: requires
---

# List elements from taps, catalogs and IX

## Description

When the operator lists elements, the elements controller shall present the
repositories discovered through each tap, the templates built into IX and the
element contributions advertised by registered marketplace catalogs, each with
its own source.

## Behavior

### Tap discovery

An organization tap yields every repository of that owner with the GitHub topic
`ix-element`. A repository tap yields that repository without a network
request. The element type is the repository name without a `-cookiecutter`
suffix. Discovery reads at most 1000 repositories and requires a complete
result. Fewer repositories than the reported total are an incomplete result. It uses the first nonempty value of `IX_GITHUB_TOKEN`, `GITHUB_TOKEN`,
`GH_TOKEN`, `IX_GHCR_TOKEN` and `CR_PAT` as authorization and sends it only to
the GitHub API origin. Redirects are refused.

The per-tap cache record keeps the npm path and JSON shape under `elements/` in
the selected cache root. A record is fresh for one hour. Without a flag, a
fresh record is used and any other record is fetched again. `--refresh` always
fetches. `--offline` reads a record of any age and performs no network request.
The two flags conflict. A record is used only when every entry names the same
tap and a repository that tap can supply. Any other record counts as absent.
Rust IX keeps an expired record for offline use.

### Listing

The listing groups tap elements by tap in tap order, then built-in templates,
then catalog offers by source. Catalog offers follow the catalog cache and the
same two flags. A private source is read with the
authorization bound to its registration (FR-083), as catalog search and
install read it. An offer shows its qualified selector
`<publisher>/<module>:<element>`, version and snapshot age. An offer is
metadata. Listing installs, activates and scaffolds nothing.

If a source fails, the listing still shows the other sources, reports one
diagnostic for each failed source and exits with the Partial outcome. When no
tap supplies an element, the listing tells the operator how to add a tap.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-145-AC-1 | A paged GitHub fixture yields the npm types, names and descriptions, sends the token only as authorization, and refuses a malformed result, a result marked incomplete and a result shorter than its reported total with a typed error. A repository tap makes no request. | Test |
| FR-145-AC-2 | A cache record written by npm IX is read without a fetch while fresh, and a record written by Rust IX has the npm shape. An expired record is fetched again and remains usable with `--offline`. `--refresh` bypasses a fresh record. | Test |
| FR-145-AC-3 | A record whose entries name another tap or an unrelated repository is not used. Offline use without a usable record returns a typed missing-cache refusal and makes no request. | Test |
| FR-145-AC-4 | The native listing groups the root tap first, then other taps, the built-in `ix-module` template and catalog offers with their selector and version. The listing leaves the project directory, tap file and module state unchanged. | Test |
| FR-145-AC-5 | One failing source yields the remaining groups, one diagnostic for that source and the Partial outcome. | Test |
| FR-145-AC-6 | An assembled listing reads a registered private catalog with exactly one request that carries the stored authorization and shows its element offers. Without a stored authorization it sends no request, reports that source and returns the Partial outcome. A listing from the cached catalog sends no request. | Test |

## Dependencies

- [npm listing requirements](./FR-010-elements-list.md)
- [Catalog release metadata](../catalog/FR-084-catalog-release-metadata.md)
- [Catalog search and cache](../catalog/FR-073-catalog-search-and-cache.md)
- [Source-bound catalog credentials](../secrets/FR-083-source-bound-catalog-credentials.md)
