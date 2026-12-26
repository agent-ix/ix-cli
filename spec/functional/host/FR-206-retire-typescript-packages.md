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

When the Rust replacement is in place and the owner has decided to go ahead,
the maintainers shall retire each TypeScript `ix` package without leaving a
maintained consumer or a requirement that depends on it.

## Behavior

Retirement covers `apps/ix`, `packages/local`, `packages/elements`,
`ix-cli-core`, `ts-plugin-kit` and the command line package of `ix-ui`.
Published versions stay installable. Planned in AGE-2382.

Both conditions apply. A finished replacement does not archive a repository.
The owner decides for each repository, and the decision is recorded on the
tracker ticket with the repository's name before the repository is archived.

A deprecation notice covers TypeScript code only:

| Package | Versions with a notice |
|---|---|
| `@agent-ix/ix` | The TypeScript versions, up to and including the last one. The Rust versions under the same name have none. |
| `@agent-ix/ix-cli-local`, `@agent-ix/ix-cli-elements`, `@agent-ix/ix-cli-core`, `@agent-ix/ts-plugin-kit`, `@agent-ix/ix-ui-cli` | All |

The notice for `@agent-ix/ix` says that unsupported platforms stay on the last
TypeScript version. A notice is a warning, so rollback by exact version still
works.

### Retire the host workspace

The maintained host shall build from the Cargo workspace. It shall not require
the TypeScript app, local or elements packages, pnpm manifests or scripts from
the old workspace. The Rust distribution keeps its npm launcher and platform
packages. The reader for the previous revision, the npm state readers and the
compatibility fixtures stay available for rollback.

A review may prepare a draft before the switch. The maintainer shall keep it
unmerged until the owner records the switch, the end of the agreed rollback
window and approval of this removal. The [slice D record](../../../plan/age-2382-retire-typescript.md)
names the consumers, replacements, notice boundaries and checks. No registry
operation follows from deleting a source directory.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-206-AC-1 | Before a package is removed, each maintained consumer has moved off it and passes its own tests, or the owner has decided to drop that consumer. | Inspection |
| FR-206-AC-2 | Each version in the table carries an npm deprecation notice that names its replacement or says there is none. Installing `@agent-ix/ix@latest` prints no deprecation notice for that package. | Inspection |
| FR-206-AC-3 | Each requirement met only by TypeScript code is marked moved, naming its successor, or withdrawn with a reason, and spec validation passes. | Inspection |
| FR-206-AC-4 | After removal from `ix-cli`, the Rust build, tests, compatibility replay and release succeed without the TypeScript sources. | Test |
| FR-206-AC-5 | Each archived repository has the owner's recorded decision that names it and is dated before the archiving and after the switch to the Rust `ix`. A repository without one is not archived. | Inspection |

## Dependencies

- [Compatibility baseline](../../../docs/compatibility.md)
