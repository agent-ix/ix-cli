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

Both commands follow the `latest` tag. A version is first published under `next`,
which switches nobody, as [FR-214](./FR-214-stage-native-candidate.md#publication-on-npm)
describes. `npm install -g @agent-ix/ix@next` installs it. The switch is the owner's
move of `latest` to that version. A defect that is found later is corrected by a
newer version.

A registry that npm is configured to use for the `@agent-ix` scope takes
precedence over both. The release notes and the package README give the
commands, the limit of the plain `ix update`, and the scope setting.

### Unsupported platforms

The owner decides which platforms are supported at the switch. They are Linux on
x86_64 and arm64 and macOS on Apple silicon. macOS on Intel is not supported. The package
declares their operating systems and processors. On any other platform npm
refuses the installation with `EBADPLATFORM` before it changes anything, so an
existing TypeScript `ix` keeps working. That message is npm's own. The release
notes and the package README name the last TypeScript version for those
platforms.

macOS on Intel is the exception. npm checks `os` and `cpu` separately, so it
installs the launcher there, also over the TypeScript `ix`. The launcher starts
nothing, exits with the kit Refused status and names the command that installs
the last TypeScript version. This also applies to an x86_64 Node.js on Apple
silicon.

If the package is installed without a binary that fits, for example with
`--force`, with `--omit=optional` or on an unsupported C library, then the
launcher starts nothing. It exits with the kit Refused status and names the
platform and the command that installs the last TypeScript version.

### Update

This extends [FR-139](./FR-139-prove-update-owner.md) and
[FR-140](./FR-140-update-through-owner.md). The host shall confirm an npm
installation only when every one of these facts holds:

- The canonical running executable is `bin/ix` of the platform package inside
  `<prefix>/lib/node_modules/@agent-ix/ix`.
- `<prefix>/bin/ix` links to the launcher of that `@agent-ix/ix`. npm makes this
  link only for a global installation.
- Both packages carry their own name and the version of the running binary.

A project-local or temporary copy stays unconfirmed. For an npm-shaped path that
is unconfirmed, the manual command is `npm install -g @agent-ix/ix@latest`.

When the operator checks or updates a confirmed npm installation, the host shall
read the version behind the `latest` tag on npmjs with `npm view`, limited to 30
seconds. This installs nothing. Only a version above the installed one is an
update, so a tag that names an older version or the last TypeScript version
changes nothing. If the version cannot be read, a check returns Partial with
`update_check_failed` and an update returns `update_failed`. With `--offline`
the host starts no npm. An update is then Refused with `update_offline`.

The host shall install exactly that version from npmjs into the same prefix. It
uses the npm in the `bin` directory of the prefix, or else the first npm in the
absolute `PATH` entries. A registry that npm is configured to use for the
`@agent-ix` scope does not apply here. `ix update --registry` stays refused.

[FR-141](./FR-141-restore-previous-binary.md) and
[FR-213](./FR-213-recover-interrupted-update.md) apply with these differences:

- npm replaces the whole package directory. The private copy is therefore that
  directory, and it lies with the journal in `<prefix>/lib/node_modules`.
- The replacement is verified when `<prefix>/bin/ix` reports the requested version
  and the npm installation is confirmed for it. The operator starts the binary
  through this launcher and Node.js, so the launcher has to work as well.
- A restore puts the former package directory and its link back. The former
  version is then confirmed again, and a later `ix update` can retry.
- npm moves the former package and link aside, each to a name `.ix-<hash>` that
  it derives from the path. It uses the same names again and fails if it finds a
  directory there. When an update ends, the host shall therefore remove two
  entries. One is the directory in the scope directory with the exact name for
  the package. The other is the symbolic link in `<prefix>/bin` with the exact
  name for `<prefix>/bin/ix`, if it leads to the launcher of this package. Both
  places can hold files of the operator, so every other entry stays.
- The command that returns to the previous version names that exact version,
  the prefix and npmjs as the registry of the scope. It records no pin.

Notices and automatic installation under
[FR-142](./FR-142-cached-update-notices.md) apply to a Cargo installation. An npm
installation is checked only when the operator asks.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-205-AC-1 | From TypeScript version 0.10.3 on each supported platform, `npm install -g @agent-ix/ix@latest` and `ix update --registry https://registry.npmjs.org/` each end with the Rust binary running under `ix`. | Test |
| FR-205-AC-2 | For each supported platform, the binary in the npm package and the one extracted from the native archive have the same recorded digest. | Test |
| FR-205-AC-3 | `ix update` on a confirmed npm installation updates through npm to the exact newer version in the same prefix. An older version behind the tag and `--check` install nothing. A project-local copy and one with mismatched package versions are unconfirmed and start no package manager. | Test |
| FR-205-AC-4 | Installing the last TypeScript version restores it, with settings, secrets and clusters usable and the age store writable by it. | Test |
| FR-205-AC-5 | On an unsupported platform other than macOS on Intel, installing over the last TypeScript version fails and that version still runs. On macOS on Intel, npm installs the launcher, which exits with the Refused status and names the command that installs 0.10.3. | Test |
| FR-205-AC-6 | With no fitting binary, the launcher starts no process, exits with the Refused status, and names the platform and the install command for the last TypeScript version. | Test |
| FR-205-AC-7 | The release notes and the package README give both switch commands and the registry setting of the scope, say that a plain `ix update` from the TypeScript version does not switch, and name the last TypeScript version for unsupported platforms. | Inspection |
| FR-205-AC-8 | An npm that fails, an unreadable registry and a package whose binary or launcher cannot run or that reports another version each leave the former version complete and running. No copy, no journal and no directory that npm moved aside remain, and a later update succeeds. Entries of the operator with similar names stay, in the scope directory and in `<prefix>/bin`. | Test |

## Dependencies

- [Candidate staging](./FR-214-stage-native-candidate.md)
- [Update owner](./FR-139-prove-update-owner.md)
- [Shared state takeover](./FR-204-take-over-shared-state.md)
