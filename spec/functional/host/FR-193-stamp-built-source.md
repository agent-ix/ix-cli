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

- The script shall take the identity from [`ix-cli-kit` source provenance](https://github.com/agent-ix/ix-cli-kit/blob/main/spec/functional/FR-007-source-provenance.md), which owns the clean, dirty and unknown rule and makes the script run on every build.
- The script shall locate the checkout from the package directory that Cargo gives it when it runs, because a shared build directory can run a script that was compiled in another checkout.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-193-AC-1 | Two checkouts that build into one directory are each stamped with their own revision, in either order. | Test |
| FR-193-AC-2 | A checkout whose only untracked file is `.cargo-ok` is `clean`. | Test |
| FR-193-AC-3 | A modified tracked file and another untracked file each make the next build `dirty`. | Test |
| FR-193-AC-4 | A source tree without a readable revision is stamped `unknown` for both revision and state. | Test |

## Dependencies

- [Candidate packaging](./FR-190-package-native-candidate.md), which refuses a candidate that is not clean
