---
id: FR-204
title: "Take over the shared state at switch-over"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-079"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-080"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: requires
---

# Take over the shared state at switch-over

## Description

When the operator runs `ix config takeover`, the Rust `ix` shall become the
writer of the shared age store that the npm `ix` wrote. It shall use the npm
`ix`'s settings, keyring entries and clusters as they are.

## Behavior

Planned in AGE-2381. Settings, keyring entries and clusters are already shared
and need no takeover. The age store does, because the npm `ix` writes it without
a lock.

### Trigger and reversal

- Only the operator's command starts a takeover, and it asks for confirmation
  that no npm `ix` is in use. Installation, update, first run, project files and
  modules never start one.
- The takeover holds for one user config root and is recorded there.
- The command is refused while a TypeScript version of `@agent-ix/ix` is on
  `PATH`. The refusal names its path.
- Before takeover, [FR-080](../secrets/FR-080-shared-age-store.md) applies: the
  npm `ix` is the only writer. The refusal of a write names the takeover
  command.
- `ix config takeover --undo` removes the record and returns the authority to
  the npm `ix`.
- The host repeats the `PATH` check before every write to the shared age store.
  After a rollback to the TypeScript version, any Rust `ix` left on the machine
  therefore refuses to write, with or without `--undo`.

A TypeScript `ix` outside `PATH`, such as one under another Node version, cannot
be found this way. The confirmation text says so.

### Writes

Writes from Rust are serialized. The host compares the stored file with the one
it read just before it replaces it, and refuses with `secret_age_busy` if they
differ. Every write keeps a form that the last npm release reads.

### Stores that are covered

| Store | After the switch |
|---|---|
| Operating-system keyring | Used as it is on each platform of [FR-079](../secrets/FR-079-os-keyring-coexistence.md) |
| Shared age store on the Linux filesystems that FR-080 admits | Read as it is, written after takeover |
| Shared age store on macOS, XFS or OverlayFS | Not readable by the Rust `ix` |

For the last row, takeover is refused with `secret_age_unavailable` and changes
nothing. The refusal names the path and the choices: enter the value again into
the keyring with `ix secrets set`, use the credential's environment variable,
move the config root to an admitted Linux filesystem, or stay on the last
TypeScript version. No `ix` command exports stored values, so moving to the
keyring needs them entered again.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-204-AC-1 | On a home written by the last npm release, with secrets in the keyring or in an age store that FR-080 admits, the Rust `ix` reads every setting and secret. After takeover it sets and removes a secret, and the last npm release then reads the result. | Test |
| FR-204-AC-2 | A failed or interrupted write leaves the earlier store readable by both. A store that changed after it was read is not overwritten. | Test |
| FR-204-AC-3 | A cluster created by the npm `ix` answers status, stop, start and teardown under the Rust `ix`. | Test |
| FR-204-AC-4 | A stored telemetry, update-check or external-domain value of `true` that the npm `ix` may have coerced from `false` is reported at takeover for the operator to confirm. | Test |
| FR-204-AC-5 | Before takeover, and after installation, update and first run without the command, a write to the shared age store is refused with `secret_shared_age_read_only` and the store is byte-for-byte unchanged. | Test |
| FR-204-AC-6 | With a TypeScript `ix` on `PATH`, takeover is refused. When one is installed after takeover, the next Rust write is refused, and the npm `ix` reads and writes the store. After `--undo`, Rust writes are refused without a TypeScript `ix` present. | Test |
| FR-204-AC-7 | On macOS, XFS and OverlayFS, takeover of an existing age store returns `secret_age_unavailable` with the path and the choices. The store is byte-for-byte unchanged and the last npm release still reads it. | Test |

## Dependencies

- [Distribution update and parity](./FR-057-distribution-update-and-parity.md)
- [Age write authority during coexistence](../../architecture/ADR-001-rust-ix-host.md#age-write-authority-during-coexistence)
