---
id: FR-034
title: "ix local refresh — Per-Chart Diff Output"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-007"
    type: "implements"
    cardinality: "1:1"
---

# Report catalog changes on refresh

## Description

`ix local refresh` compares the previous snapshot for the selected organization
with the newly discovered catalog. It reports new and changed charts while
retaining the last good catalog on failure. [FR-091](FR-091-ghcr-deployable-discovery.md)
owns discovery and [FR-162](FR-162-present-local-operations.md) owns the report.

## Behavior

The historical npm replay retains the previous format, call names and
name-only comparisons as evidence. The native host compares full repository
identities and presents the result through the Rust renderer. The npm
component calls, JavaScript exceptions and annotation-based display names
ended with that workspace.

Read the matching previous snapshot before replacing it. Force discovery.
If discovery fails, return the command error and preserve the snapshot.
On success, compare repository pins and report the change rows or unchanged
count. The JSON count covers all deployables, including those without changes.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-034-AC-1 | Show a separate change row for each new or changed chart. | Test |
| FR-034-AC-2 | Show the new version for an addition and both old and new versions for a version change. Report a digest change when a version is republished. | Test |
| FR-034-AC-3 | Compare against the snapshot held before the successful refresh replaces it. Distinguish repositories with the same chart name. | Test |
| FR-034-AC-4 | With no matching snapshot, report fresh entries as new. Never substitute another organization's snapshot. | Test |
| FR-034-AC-5 | For an unchanged catalog, show the deployable count and no change rows. | Test |
| FR-034-AC-6 | A failed discovery reports failure, leaves the last good snapshot available and emits no success report. | Test |

## Dependencies

- **implements**: ix-cli/spec/usecase/[US-007](../../usecase/US-007-refresh-registry-visibility.md)
