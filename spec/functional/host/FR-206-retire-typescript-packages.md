---
id: FR-206
title: "Retire the TypeScript ix packages"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-204"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-205"
    type: requires
---

# Retire the TypeScript ix packages

## Description

When the Rust replacement is in place, each TypeScript `ix` package shall be
retired without leaving a maintained consumer or a requirement that depends on
it.

## Behavior

Retirement covers `apps/ix`, `packages/local`, `packages/elements`,
`ix-cli-core`, `ts-plugin-kit` and the command line package of `ix-ui`.
Published versions stay installable. Planned in AGE-2382.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-206-AC-1 | Before a package is removed, each maintained consumer has moved off it and passes its own tests, or the owner has decided to drop that consumer. | Inspection |
| FR-206-AC-2 | Each published package carries an npm deprecation notice that names its replacement or says there is none. | Inspection |
| FR-206-AC-3 | Each requirement met only by TypeScript code is marked moved, naming its successor, or withdrawn with a reason, and spec validation passes. | Inspection |
| FR-206-AC-4 | After removal from `ix-cli`, the Rust build, tests, compatibility replay and release succeed without the TypeScript sources. | Test |

## Dependencies

- [Compatibility baseline](../../../docs/compatibility.md)
