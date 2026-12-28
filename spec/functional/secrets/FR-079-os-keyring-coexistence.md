---
id: FR-079
title: "Use existing OS keyring entries"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: requires
  - target: "ix://agent-ix/ix-cli-kit/FR-014"
    type: requires
---

## Description

The Rust keyring provider shall operate on the npm entrypoint's existing `ix-cli` service and `<plugin>.<secret>` account for each legacy credential.

## Behavior

- The provider shall reuse the kit credential types and platform adapter where it addresses the same OS item. Where the kit's native target or attributes differ from the pinned npm binding, the provider shall supply an adapter for the legacy identity through the kit's credential interface. This includes verifying the Windows Credential Manager target, macOS Keychain service and account, and Linux Secret Service collection and item attributes.
- When a keyring is first needed, the capability probe shall assess the selected credential store independently of whether the requested entry exists. Probe state belongs to the invocation. The probe shall perform zero credential writes. Each operation shall preserve typed absent, locked or denied, unavailable and backend-failed outcomes.
- `status` shall return presence metadata. `delete` shall distinguish removed from already absent. When the operator unlocks a pinned keyring after a failure, a new invocation shall address the same entry directly. The provider shall require zero credential copies or re-entry to resume.
- On Linux the provider shall use only Secret Service. The npm binding stores credentials in the kernel keyring when it cannot initialize Secret Service, and the provider does not read them. Such a credential is reported as unset. If the `keyring` backend is selected and Secret Service is still missing, the keyring is reported as unavailable. The operator enters the credential again.
- The platform tests for FR-079-AC-1 and FR-079-AC-3 write to the operating-system store. They are ignored by default and run only when the operator sets `IX_TEST_PLATFORM_KEYRING=disposable` on a store provisioned for testing, with `IX_TEST_NPM_KEYRING_MODULE` naming the installed directory of the pinned npm binding.
- macOS asks the user before a program reads a Keychain item that another program created. In the macOS platform test a person answers those dialogs, unless `IX_TEST_KEYCHAIN_HEADLESS=1` is set. A headless run signs copies of Node and of the test program with one designated requirement, disables dialogs in the Rust process and checks that macOS refuses Rust a read, an update and a deletion of the npm item with `secret_keyring_locked`. It then adds both programs to the item's partition list with the password of the disposable Keychain. macOS resets that list to the updating program at each update, so the run repeats this step after Rust updates the item. A user meets the same dialog when npm next reads an item that Rust updated. This changes neither the item's value nor the npm binding, and does not test the dialog itself. With and without `IX_TEST_KEYCHAIN_HEADLESS`, the test then makes the disposable Keychain read-only and checks that Rust reads its own item, that an update and a deletion return `secret_keyring_unavailable`, and that the item keeps its value.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-079-AC-1 | On Linux Secret Service, macOS Keychain and Windows Credential Manager, a provisioned test store accepts a synthetic item from the pinned npm binding. Rust reads and updates that same item, npm observes the update, and deletion through each implementation is observed by the other. A second item retains its original value. | Test |
| FR-079-AC-2 | A locked or unavailable isolated keyring returns the matching code, including after a successful probe followed by failure. The fixture shows no alternate entry, stored-value overwrite or backend switch. After unlock, a new invocation reads the original synthetic value. | Test |
| FR-079-AC-3 | A functioning store with a missing key reports absent and already absent for status and deletion respectively. An unsupported target produces the unavailable error. | Test |
| FR-079-AC-4 | When macOS refuses a read, an update or a deletion of an existing Keychain item because the user denied it, authentication failed or the session cannot ask, the provider returns `secret_keyring_locked` and the item keeps its value. When macOS reports that the keychain is missing, invalid, read-only or not available, the provider returns `secret_keyring_unavailable`. | Test |

## Dependencies

- [Host credential and keyring identity](../../architecture/ADR-001-rust-ix-host.md#configuration-and-credentials)
