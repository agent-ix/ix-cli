---
id: FR-193
title: "Stamp a build with the source it was built from"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Stamp a build with the source it was built from

## Description

When Cargo builds the Rust IX host, the build script shall record the revision and state of the checkout that holds the package being built.

## Behavior

- The script shall locate the checkout from the package directory that Cargo gives it when it runs.
- The script shall run on every build, so that a build directory shared between checkouts cannot keep the stamp of another one.
- The state is `clean` when Git reports no modified or untracked file, `dirty` when it reports one and `unknown` without a readable revision.
- The `.cargo-ok` file that Cargo adds to the checkouts it installs from shall not count as a modification.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-193-AC-1 | Two checkouts that build into one directory are each stamped with their own revision, in either order. | Test |
| FR-193-AC-2 | A checkout whose only untracked file is `.cargo-ok` is `clean`. | Test |
| FR-193-AC-3 | A checkout with another untracked file is `dirty` on the next build. | Test |

## Dependencies

- [Candidate packaging](./FR-190-package-native-candidate.md), which refuses a candidate that is not clean
