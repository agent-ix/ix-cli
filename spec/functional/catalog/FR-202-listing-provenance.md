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
whether that publisher is Agent IX, and the review recorded for the release.

## Behavior

One official catalog lists many publishers. A source registration therefore
binds the set of publisher names it may list, and each entry names one of
them. A listed entry carries the publisher's verified repository and the
reviewer and date of the accepted change. Search, the install plan and the
installed list show `agent-ix` entries as first party and every other entry as
community. Planned in AGE-2380.

This changes the single publisher per source of
[FR-072](./FR-072-catalog-sources.md).

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-202-AC-1 | Search, install plan and installed list show publisher, first-party or community, and reviewer, in text and JSON. | Test |
| FR-202-AC-2 | A source that lists a publisher outside its registered set is rejected as a whole, including from cache. | Test |
| FR-202-AC-3 | A community entry that claims `agent-ix`, or a root of [FR-200](../optional/FR-200-reserve-tool-roots.md), is refused at validation and install. | Test |

## Dependencies

- [Module admission](../modules/FR-061-verify-and-admit-module-candidates.md)
