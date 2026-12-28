---
id: FR-202
title: "Show who published and who reviewed a listed release"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-072"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-084"
    type: requires
---

# Show who published and who reviewed a listed release

## Description

When the host presents a module from a catalog, it shall show its publisher,
its source, whether it is first party, and the review recorded for the release.

## Behavior

### First party

The source decides, because an operator can register a source under any
publisher name. A module is first party only when its publisher is `agent-ix`
and it comes from one of these sources:

- the `official` registration that the distribution supplies
- a private registration whose HTTPS index endpoint the distribution names as
  an Agent IX endpoint: `https://raw.githubusercontent.com/agent-ix/private-catalog/HEAD/ix-index.json`.
  The endpoint's text names no private product.

Every other catalog module is community, including one that an operator source
publishes as `agent-ix`. The install plan for such a module says that the source
is not an Agent IX source. A linked directory is shown as linked. Receipts record
linked content under the source ID `local-link`, so an operator cannot register
that ID or `official`.

### Publishers in one catalog

The top-level `publisher` of the official index stays `agent-ix`, as
[FR-072](./FR-072-catalog-sources.md) and the official catalog requirement of
AGE-2370 state. It names who operates the catalog. The official index adds two
things:

- a `publishers` list, with the name and verified repository of each publisher
- a `publisher` on each entry of another publisher. An entry without one belongs
  to the catalog's publisher.

A new publisher therefore needs a catalog change and no new `ix` release. Every
other source keeps the single publisher of FR-072, and its index cannot carry
either addition.

The entry's publisher, name and version identify the release through search,
resolution, artifact selection and lock replay. The host records the selected
reviewer and date in the receipt, so a later index change cannot rewrite an
installed copy's review. An entry without a review appears as not reviewed.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-202-AC-1 | Search, install plan and installed list show publisher, source, first-party or community, and reviewer or not reviewed, in text and JSON. | Test |
| FR-202-AC-2 | An official index with an entry whose publisher is not in its `publishers` list is rejected as a whole, including from cache. So is another source's index that lists a second publisher. | Test |
| FR-202-AC-3 | A module from an operator source registered with publisher `agent-ix` is shown as community in all three views, and its install plan carries the notice. If it claims a root of [FR-200](../optional/FR-200-reserve-tool-roots.md), installation is refused with no receipt. | Test |
| FR-202-AC-4 | An official entry of another publisher is shown as community. If it claims a root of FR-200, validation and installation refuse it. | Test |
| FR-202-AC-5 | A private source is first party only at an endpoint that the distribution names. The same index at another endpoint is community. | Test |
| FR-202-AC-6 | The host takes an index with assignments from the endpoint above and shows its modules as first party. It refuses the same index from another path of that host with `catalog_index_invalid`. | Test |

## Dependencies

- [Module admission](../modules/FR-061-verify-and-admit-module-candidates.md)
