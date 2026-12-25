---
id: FR-205
title: "Deliver the Rust ix through the npm package"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-139"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-140"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-141"
    type: requires
---

# Deliver the Rust ix through the npm package

## Description

When `@agent-ix/ix` is installed or updated from npm, the package shall put the
released Rust `ix` binary on `PATH`.

## Behavior

The package carries no TypeScript command code. The host recognizes a confirmed
npm installation as an update owner beside Cargo. The last TypeScript version
stays installable by its exact version. Planned in AGE-2381.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-205-AC-1 | Updating from the last TypeScript release with its own `ix update` ends with the Rust binary running under `ix` on each supported platform. | Test |
| FR-205-AC-2 | The installed binary has the digest of the release archive for that platform. An unsupported platform fails installation with a message that names the last TypeScript version. | Test |
| FR-205-AC-3 | `ix update` on a confirmed npm installation updates through npm. | Test |
| FR-205-AC-4 | Installing the last TypeScript version restores it, with settings, secrets and clusters usable. | Test |

## Dependencies

- [Update owner](./FR-139-prove-update-owner.md)
