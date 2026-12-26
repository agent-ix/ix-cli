---
id: FR-205
title: "Deliver the Rust ix through the npm package"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-139"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-140"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-141"
    type: requires
---

# Deliver the Rust ix through the npm package

## Description

When `@agent-ix/ix` is installed from `https://registry.npmjs.org/` on a
supported platform, the package shall put the released Rust `ix` binary on
`PATH`.

## Behavior

The package carries no TypeScript command code. Its launcher is a small
JavaScript file, because npm starts a package through Node.js. The last TypeScript version
stays installable by its exact version. Planned in AGE-2381.

### Registry

The package and its platform packages are published on npmjs only. The `ix
update` of TypeScript version 0.10.3 looks in `https://npm.pkg.github.com/` by
default, which does not have the package. It fails with exit 1 and leaves the
TypeScript `ix` in place. A user switches with one of these commands:

- `npm install -g @agent-ix/ix@latest`
- `ix update --registry https://registry.npmjs.org/`

A registry that npm is configured to use for the `@agent-ix` scope takes
precedence over both. The release notes and the package README give the
commands, the limit of the plain `ix update`, and the scope setting.

### Unsupported platforms

The owner decides which platforms are supported at the switch. The package
declares their operating systems and processors. On any other platform npm
refuses the installation with `EBADPLATFORM` before it changes anything, so an
existing TypeScript `ix` keeps working. That message is npm's own. The release
notes and the package README name the last TypeScript version for those
platforms.

If the package is installed without a binary that fits, for example with
`--force`, with `--omit=optional` or on an unsupported C library, then the
launcher starts nothing. It exits with the kit Refused status and names the
platform and the command that installs the last TypeScript version.

### Update

This changes [FR-139-AC-1](./FR-139-prove-update-owner.md) and
[FR-140-AC-1](./FR-140-update-through-owner.md), under which an npm-shaped path
is unconfirmed. The host confirms an npm installation when the running binary is
the one in the platform package of a global `@agent-ix/ix` and both packages
carry the version of that binary. A project-local or temporary copy stays
unconfirmed. An update installs the exact newer version from npmjs with the npm
that owns the global root, and [FR-141](./FR-141-restore-previous-binary.md)
applies with the package version in place of the Cargo receipt.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-205-AC-1 | From TypeScript version 0.10.3 on each supported platform, `npm install -g @agent-ix/ix@latest` and `ix update --registry https://registry.npmjs.org/` each end with the Rust binary running under `ix`. | Test |
| FR-205-AC-2 | For each supported platform, the binary in the npm package and the one extracted from the native archive have the same recorded digest. | Test |
| FR-205-AC-3 | `ix update` on a confirmed npm installation updates through npm. A project-local copy and one with mismatched package versions are unconfirmed and start no package manager. | Test |
| FR-205-AC-4 | Installing the last TypeScript version restores it, with settings, secrets and clusters usable and the age store writable by it. | Test |
| FR-205-AC-5 | On an unsupported platform, installing over the last TypeScript version fails and that version still runs. | Test |
| FR-205-AC-6 | With no fitting binary, the launcher starts no process, exits with the Refused status, and names the platform and the install command for the last TypeScript version. | Test |
| FR-205-AC-7 | The release notes and the package README give both switch commands, say that a plain `ix update` from the TypeScript version does not switch, and name the last TypeScript version for unsupported platforms. | Inspection |

## Dependencies

- [Candidate staging](./FR-214-stage-native-candidate.md)
- [Update owner](./FR-139-prove-update-owner.md)
- [Shared state takeover](./FR-204-take-over-shared-state.md)
