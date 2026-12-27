---
id: FR-140
title: "Check and update through the confirmed owner"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-139"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-141"
    type: requires
---

# Check and update through the confirmed owner

## Description

When the operator runs `ix update`, the Rust host shall update the binary only through its confirmed owner and otherwise report the manual action. This requirement covers Cargo, and [FR-205](./FR-205-deliver-through-npm.md) covers npm.

## Behavior

- When the installation is unconfirmed, both modes shall succeed with manual instructions that name the Rust releases, the Cargo command and the reason. When the installation is pinned, both modes shall succeed, name the pin and give the command that replaces it. Neither starts a package manager.
- When the operator passes `--check` for a confirmed installation, the host shall report Cargo's branch tracking through the kit, the installed commit and the current head of the official repository. A check installs nothing and leaves the cached notice unchanged. If the head cannot be read, then the host shall complete the report, emit `update_check_failed` and return the kit Partial outcome.
- When the operator requests an update of a confirmed installation, the host shall compare the installed commit with the current head. Equal commits succeed without starting Cargo. Otherwise the host shall delegate to the kit self-update for the same package and root, then apply [post-update verification](./FR-141-restore-previous-binary.md). An unreadable head does not block an explicit update.
- The kit shall run Cargo with `--locked`, so that the update builds the dependency versions recorded in the installed commit. It shall start Cargo in the directory of the installed binary with only the absolute `PATH` entries, so that the caller's directory cannot select the program that updates `ix`.
- When the operator passes `--offline`, the host shall make zero remote calls. `--check --offline` reports the cached candidate with its age, or that none is cached. An offline update of a confirmed installation is Refused with `update_offline`.
- The operator's explicit update runs in CI. CI suppresses only [automatic work](./FR-142-cached-update-notices.md).
- A Cargo launch or build failure shall return `update_failed` with the kit Internal outcome and keep the installed binary.
- The kit names no package when it calls Cargo, so the repository shall contain exactly one package with an executable target.
- Update and check shall start no deployment and change no server, module, other npm package or configuration.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-140-AC-1 | Unconfirmed and pinned fixtures succeed in both modes with the manual command and make zero manager and source calls. A sentinel npm sibling is unchanged and its manager is never called. | Test |
| FR-140-AC-2 | A confirmed check reports the installed commit, the available commit and branch tracking with zero manager calls and zero writes. A failed head lookup returns Partial with `update_check_failed`. | Test |
| FR-140-AC-3 | A confirmed update with a newer head calls Cargo once with the official repository and reports both commits. An equal head makes zero manager calls. An unreadable head still calls Cargo. The update succeeds with `CI` set. | Test |
| FR-140-AC-4 | `--offline` makes zero source and manager calls. The check reports the cached candidate and its age. The update is Refused with `update_offline`. | Test |
| FR-140-AC-5 | A failing and a missing Cargo each return `update_failed` and leave the binary and receipt byte-for-byte unchanged. | Test |
| FR-140-AC-6 | The repository has exactly one package with an executable target, and that package is `ix`. | Test |
| FR-140-AC-7 | An update started in a project directory calls the operator's Cargo with `--locked` from the directory of the installed binary. A `cargo` in a relative `PATH` entry is never called. | Test |

## Dependencies

- [Update owner](./FR-139-prove-update-owner.md)
- [Kit self-update](https://github.com/agent-ix/ix-cli-kit/blob/main/spec/functional/FR-018-self-update.md)
